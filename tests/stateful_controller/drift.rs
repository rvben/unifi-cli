//! Checks the twin's contract against a real controller, using GET only.
//!
//! Ignored by default because it needs a controller. `make check-twin` runs it
//! with `UNIFI_HOST` and `UNIFI_API_KEY`, or the default profile of the CLI's
//! config file. Failures name fields and endpoints, never stored values.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::contract::{DEFAULT_PAGE, Kind, MAX_PAGE, POLICY_TYPES};

struct Live {
    http: reqwest::Client,
    base: String,
}

impl Live {
    fn connect() -> Self {
        let from_env = std::env::var("UNIFI_HOST")
            .ok()
            .zip(std::env::var("UNIFI_API_KEY").ok());
        let (host, key) = from_env.unwrap_or_else(|| {
            let dir = std::env::var_os("XDG_CONFIG_HOME")
                .map(std::path::PathBuf::from)
                .or_else(|| dirs::home_dir().map(|home| home.join(".config")))
                .expect("a config directory");
            let path = dir.join("unifi").join("config.toml");
            let text = std::fs::read_to_string(&path).unwrap_or_else(|_| {
                panic!(
                    "set UNIFI_HOST and UNIFI_API_KEY, or create {}",
                    path.display()
                )
            });
            let config: toml::Table = text
                .parse()
                .unwrap_or_else(|_| panic!("{} is not valid TOML", path.display()));
            let field = |name: &str| {
                config
                    .get(name)
                    .and_then(|value| value.as_str())
                    .unwrap_or_else(|| panic!("{} has no {name}", path.display()))
                    .to_string()
            };
            (field("host"), field("api_key"))
        });
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("X-API-KEY", key.parse().expect("a usable API key"));
        let insecure = std::env::var("UNIFI_ACCEPT_INVALID_CERTS").as_deref() == Ok("true");
        Self {
            http: reqwest::Client::builder()
                .default_headers(headers)
                .danger_accept_invalid_certs(insecure)
                .timeout(std::time::Duration::from_secs(20))
                .build()
                .expect("HTTP client"),
            base: if host.contains("://") {
                host.trim_end_matches('/').to_string()
            } else {
                format!("https://{}", host.trim_end_matches('/'))
            },
        }
    }

    async fn get(&self, path: &str) -> (u16, Value) {
        let response = self
            .http
            .get(format!("{}/proxy/network{path}", self.base))
            .send()
            .await
            .unwrap_or_else(|e| panic!("controller unreachable: {}", e.without_url()));
        let status = response.status().as_u16();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    async fn records(&self, path: &str) -> Vec<Value> {
        let (status, body) = self.get(path).await;
        assert_eq!(status, 200, "{path}");
        body["data"].as_array().cloned().unwrap_or_default()
    }
}

/// The fields a write of this policy type must carry, as the spec states them.
fn spec_fields(schemas: &Value, reference: &str) -> BTreeMap<String, String> {
    let name = reference.trim_start_matches("#/components/schemas/");
    let schema = &schemas[name];
    let required: BTreeSet<&str> = schema["required"]
        .as_array()
        .unwrap_or_else(|| panic!("{name} lists no required fields"))
        .iter()
        .filter_map(Value::as_str)
        .filter(|field| !matches!(*field, "type" | "enabled"))
        .collect();
    let mut fields = BTreeMap::new();
    for part in schema["allOf"].as_array().into_iter().flatten() {
        for (field, rule) in part["properties"].as_object().into_iter().flatten() {
            let kind = match (rule["type"].as_str(), rule["maxLength"].as_u64()) {
                (Some("integer"), _) => rule["maximum"].as_u64().map(Kind::UpTo),
                (Some("string"), Some(max)) => Some(Kind::Bounded(max as usize)),
                (Some("string"), None) => Some(Kind::Text),
                _ => None,
            };
            let optional = if required.contains(field.as_str()) {
                ""
            } else {
                " (optional)"
            };
            fields.insert(field.clone(), format!("{kind:?}{optional}"));
        }
    }
    fields
}

#[tokio::test]
#[ignore = "needs a real controller; run `make check-twin`"]
async fn the_twin_agrees_with_a_real_controller() {
    let live = Live::connect();

    let (status, spec) = live.get("/api-docs/integration.json").await;
    assert_eq!(status, 200, "the controller serves its API document");
    println!("controller version {}", spec["info"]["version"]);
    let schemas = &spec["components"]["schemas"];
    let mapping = schemas["Create or update DNS policy"]["discriminator"]["mapping"]
        .as_object()
        .expect("DNS policy types");
    let actual: BTreeMap<&str, _> = mapping
        .iter()
        .map(|(name, schema)| {
            (
                name.as_str(),
                spec_fields(schemas, schema.as_str().unwrap()),
            )
        })
        .collect();
    let expected: BTreeMap<&str, BTreeMap<String, String>> = POLICY_TYPES
        .iter()
        .map(|policy| {
            let fields = policy.fields.iter();
            let fields = fields.map(|(name, kind)| (name.to_string(), format!("{:?}", Some(kind))));
            (policy.name, fields.collect())
        })
        .collect();
    assert_eq!(actual, expected, "DNS policy fields (left: controller)");

    let collection = &spec["paths"]["/v1/sites/{siteId}/dns/policies"];
    let policy = &spec["paths"]["/v1/sites/{siteId}/dns/policies/{dnsPolicyId}"];
    assert!(collection["post"]["responses"]["201"].is_object());
    assert!(policy["put"]["responses"]["200"].is_object());
    assert!(policy["delete"]["responses"]["200"].is_object());
    let limit = collection["get"]["parameters"]
        .as_array()
        .and_then(|parameters| parameters.iter().find(|p| p["name"] == "limit"))
        .expect("a limit parameter");
    assert_eq!(limit["schema"]["default"], DEFAULT_PAGE);
    assert_eq!(limit["schema"]["maximum"], MAX_PAGE);

    let sites = live.records("/integration/v1/sites").await;
    let site = sites[0]["id"].as_str().expect("site id");
    let missing = "00000000-0000-0000-0000-000000000000";
    let (status, body) = live
        .get(&format!(
            "/integration/v1/sites/{site}/dns/policies/{missing}"
        ))
        .await;
    assert_eq!(status, 404);
    assert_eq!(body["code"], "api.resource-not-found");

    let networks = live.records("/api/s/default/rest/networkconf").await;
    let network = networks
        .iter()
        .find(|network| network["dhcpd_enabled"] == true)
        .expect("a network with a DHCP server");
    let twin_network = crate::lan();
    for field in ["_id", "name", "dhcpd_enabled", "dhcpd_dns_enabled"]
        .into_iter()
        .chain(["dhcpd_dns_1", "dhcpd_dns_2", "dhcpd_dns_3", "dhcpd_dns_4"])
    {
        assert_eq!(
            std::mem::discriminant(&network[field]),
            std::mem::discriminant(&twin_network[field]),
            "type of networkconf field {field}"
        );
    }

    // Clients are read before users: one that connects between the two reads
    // is then in both, not only in the second.
    let clients = live.records("/api/s/default/stat/sta").await;
    let users = live.records("/api/s/default/rest/user").await;
    assert!(!clients.is_empty(), "needs at least one connected client");
    let ids: BTreeSet<&str> = users
        .iter()
        .filter_map(|user| user["_id"].as_str())
        .collect();
    let unknown = clients
        .iter()
        .filter(|client| !client["_id"].as_str().is_some_and(|id| ids.contains(id)))
        .count();
    assert_eq!(unknown, 0, "connected clients without a rest/user record");
}
