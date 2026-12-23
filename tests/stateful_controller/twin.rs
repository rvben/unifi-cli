//! A controller that remembers what it was told.
//!
//! The mocks in `mock_server.rs` answer each request from a script, so a test
//! states both what the CLI sends and what it gets back. This twin holds the
//! records instead: a write changes them and later reads show the result, which
//! lets a test run several commands and check where the controller ended up.
//!
//! DNS policy rules, status codes and the error bodies of failed reads come
//! from a real controller (see `contract.rs`). Two behaviours are assumptions,
//! since checking them would take a write: the body of a 400 for an invalid
//! policy, and a legacy `rest/` PUT merging the fields it is given into the
//! stored record.

use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Value, json};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use crate::contract::{DEFAULT_PAGE, MAX_PAGE, violation};

const API_KEY: &str = "test-key";
const SITE: &str = "51700000-0000-4000-8000-000000000001";
const LEGACY: &str = "/proxy/network/api/s/default/";
const INTEGRATION: &str = "/proxy/network/integration/v1/sites";

#[derive(Default)]
struct State {
    policies: Vec<Value>,
    networks: Vec<Value>,
    users: Vec<Value>,
    created: u32,
    /// Every request that was not a GET, as `METHOD path`.
    writes: Vec<String>,
    /// Requests for routes the twin does not implement.
    unhandled: Vec<String>,
}

pub struct ControllerTwin {
    server: MockServer,
    state: Arc<Mutex<State>>,
    home: tempfile::TempDir,
}

impl ControllerTwin {
    pub async fn start() -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(Handler(state.clone()))
            .mount(&server)
            .await;
        Self {
            server,
            state,
            home: tempfile::tempdir().expect("temporary home"),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("twin state")
    }

    /// Store a DNS policy as if it had been created earlier; returns its id.
    pub fn seed_policy(&self, body: Value) -> String {
        assert_eq!(violation(&body), None, "seeded policy must be valid");
        let stored = self.state().store_policy(body);
        stored["id"].as_str().expect("policy id").to_string()
    }

    pub fn seed_network(&self, record: Value) {
        self.state().networks.push(record);
    }

    pub fn seed_user(&self, record: Value) {
        self.state().users.push(record);
    }

    pub fn policies(&self) -> Vec<Value> {
        self.state().policies.clone()
    }

    pub fn networks(&self) -> Vec<Value> {
        self.state().networks.clone()
    }

    pub fn users(&self) -> Vec<Value> {
        self.state().users.clone()
    }

    pub fn writes(&self) -> Vec<String> {
        self.state().writes.clone()
    }

    /// Run the real binary against this controller, isolated from the
    /// developer's own configuration and credentials.
    fn run(&self, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_unifi"));
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("UNIFI_") {
                command.env_remove(key);
            }
        }
        let output = command
            .env("HOME", self.home.path())
            .env("XDG_CONFIG_HOME", self.home.path())
            .env("APPDATA", self.home.path())
            .args(["--host", &self.server.uri(), "--api-key", API_KEY])
            .args(["--output", "json", "--yes"])
            .args(args)
            .stdin(Stdio::null())
            .output()
            .expect("run the unifi binary");
        let unhandled = self.state().unhandled.clone();
        assert!(
            unhandled.is_empty(),
            "`{}` used routes the twin does not implement: {unhandled:?}",
            args.join(" ")
        );
        output
    }

    /// Run a command that must succeed and return the JSON it printed.
    pub fn ok(&self, args: &[&str]) -> Value {
        let output = self.run(args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "`{}`: {stderr}", args.join(" "));
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|e| panic!("`{}` printed invalid JSON: {e}", args.join(" ")))
    }

    /// Run a command that must fail and return the kind of error it reported.
    pub fn fails(&self, args: &[&str]) -> String {
        let output = self.run(args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "`{}` succeeded", args.join(" "));
        let envelope: Value = serde_json::from_str(stderr.lines().last().unwrap_or_default())
            .unwrap_or_else(|e| panic!("no error envelope ({e}): {stderr}"));
        envelope["error"]["kind"]
            .as_str()
            .unwrap_or_else(|| panic!("error without a kind: {envelope}"))
            .to_string()
    }
}

struct Handler(Arc<Mutex<State>>);

impl Respond for Handler {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let mut state = self.0.lock().expect("twin state");
        let method = request.method.as_str();
        let path = request.url.path();
        if method != "GET" {
            state.writes.push(format!("{method} {path}"));
        }
        if request.headers.get("x-api-key").map(|v| v.as_bytes()) != Some(API_KEY.as_bytes()) {
            return ResponseTemplate::new(401);
        }
        let response = if let Some(resource) = path.strip_prefix(LEGACY) {
            state.legacy(method, resource, request)
        } else if path == INTEGRATION && method == "GET" {
            Some(page(&[json!({"id": SITE, "name": "Default"})], request))
        } else {
            path.strip_prefix(&format!("{INTEGRATION}/{SITE}/dns/policies"))
                .and_then(|rest| state.dns(method, rest.trim_start_matches('/'), request))
        };
        response.unwrap_or_else(|| {
            state.unhandled.push(format!("{method} {path}"));
            ResponseTemplate::new(501)
        })
    }
}

impl State {
    fn store_policy(&mut self, mut body: Value) -> Value {
        self.created += 1;
        body["id"] = format!("00000000-0000-4000-8000-{:012}", self.created).into();
        body["metadata"] = json!({"origin": "USER_DEFINED"});
        self.policies.push(body.clone());
        body
    }

    fn dns(&mut self, method: &str, id: &str, request: &Request) -> Option<ResponseTemplate> {
        if id.is_empty() {
            return match method {
                "GET" => Some(page(&self.policies, request)),
                "POST" => Some(match valid_policy(request) {
                    Ok(body) => ResponseTemplate::new(201).set_body_json(self.store_policy(body)),
                    Err(reason) => invalid_request(&reason),
                }),
                _ => None,
            };
        }
        let Some(index) = self.policies.iter().position(|policy| policy["id"] == id) else {
            return Some(integration_error(
                404,
                "api.resource-not-found",
                "Requested resource does not exist",
            ));
        };
        match method {
            "GET" => Some(ResponseTemplate::new(200).set_body_json(&self.policies[index])),
            // A PUT replaces the policy: every field is required, so nothing
            // is carried over from the stored one but its identity.
            "PUT" => Some(match valid_policy(request) {
                Ok(mut body) => {
                    body["id"] = id.into();
                    body["metadata"] = self.policies[index]["metadata"].clone();
                    self.policies[index] = body.clone();
                    ResponseTemplate::new(200).set_body_json(body)
                }
                Err(reason) => invalid_request(&reason),
            }),
            "DELETE" => {
                self.policies.remove(index);
                Some(ResponseTemplate::new(200))
            }
            _ => None,
        }
    }

    fn legacy(
        &mut self,
        method: &str,
        resource: &str,
        request: &Request,
    ) -> Option<ResponseTemplate> {
        if method == "GET" {
            return match resource {
                "rest/networkconf" => Some(legacy_ok(&self.networks)),
                // A connected client carries the id of its `rest/user` record,
                // so the twin serves one set of records for both.
                "rest/user" | "stat/sta" => Some(legacy_ok(&self.users)),
                _ => None,
            };
        }
        let (records, id) = if let Some(id) = resource.strip_prefix("rest/networkconf/") {
            (&mut self.networks, id)
        } else {
            (&mut self.users, resource.strip_prefix("rest/user/")?)
        };
        if method != "PUT" {
            return None;
        }
        let record = records.iter_mut().find(|record| record["_id"] == id)?;
        let body: Value = serde_json::from_slice(&request.body).ok()?;
        for (key, value) in body.as_object()? {
            record[key] = value.clone();
        }
        Some(legacy_ok(std::slice::from_ref(record)))
    }
}

fn legacy_ok(data: &[Value]) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"meta": {"rc": "ok"}, "data": data}))
}

fn valid_policy(request: &Request) -> Result<Value, String> {
    let body: Value = serde_json::from_slice(&request.body).map_err(|e| e.to_string())?;
    match violation(&body) {
        Some(reason) => Err(reason),
        None => Ok(body),
    }
}

fn invalid_request(reason: &str) -> ResponseTemplate {
    integration_error(400, "api.request.validation", reason)
}

fn integration_error(status: u16, code: &str, message: &str) -> ResponseTemplate {
    ResponseTemplate::new(status)
        .set_body_json(json!({"statusCode": status, "code": code, "message": message}))
}

fn page(records: &[Value], request: &Request) -> ResponseTemplate {
    let query = |name: &str, default: usize| {
        request
            .url
            .query_pairs()
            .find(|(key, _)| key == name)
            .map_or(Some(default), |(_, value)| value.parse().ok())
    };
    let (Some(offset), Some(limit)) = (query("offset", 0), query("limit", DEFAULT_PAGE)) else {
        return invalid_request("invalid paging");
    };
    if limit > MAX_PAGE {
        return invalid_request("limit is above the maximum");
    }
    let data: Vec<&Value> = records.iter().skip(offset).take(limit).collect();
    ResponseTemplate::new(200).set_body_json(json!({
        "offset": offset, "limit": limit, "count": data.len(),
        "totalCount": records.len(), "data": data,
    }))
}
