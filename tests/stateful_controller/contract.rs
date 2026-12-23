//! What a UniFi Network controller accepts and answers for DNS policies.
//!
//! Taken from the OpenAPI document a controller serves about itself at
//! `/proxy/network/api-docs/integration.json`, version 11.1.61. The twin
//! enforces this table and `drift.rs` compares it with a real controller, so
//! the two cannot disagree about what the contract is.

pub const DEFAULT_PAGE: usize = 25;
pub const MAX_PAGE: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A string the spec gives no length for.
    Text,
    /// A non-empty string of at most this many characters.
    Bounded(usize),
    /// An integer from zero to this value.
    UpTo(u64),
}

pub struct PolicyType {
    pub name: &'static str,
    /// Fields a write must carry besides `type` and `enabled`.
    pub fields: &'static [(&'static str, Kind)],
}

const DOMAIN: Kind = Kind::Bounded(127);
const PORT: Kind = Kind::UpTo(65_535);
const HOST_TTL: Kind = Kind::UpTo(86_400);
const CNAME_TTL: Kind = Kind::UpTo(604_800);

pub const POLICY_TYPES: &[PolicyType] = &[
    PolicyType {
        name: "A_RECORD",
        fields: &[
            ("domain", DOMAIN),
            ("ipv4Address", Kind::Text),
            ("ttlSeconds", HOST_TTL),
        ],
    },
    PolicyType {
        name: "AAAA_RECORD",
        fields: &[
            ("domain", DOMAIN),
            ("ipv6Address", Kind::Text),
            ("ttlSeconds", HOST_TTL),
        ],
    },
    PolicyType {
        name: "CNAME_RECORD",
        fields: &[
            ("domain", DOMAIN),
            ("targetDomain", DOMAIN),
            ("ttlSeconds", CNAME_TTL),
        ],
    },
    PolicyType {
        name: "MX_RECORD",
        fields: &[
            ("domain", DOMAIN),
            ("mailServerDomain", DOMAIN),
            ("priority", PORT),
        ],
    },
    PolicyType {
        name: "TXT_RECORD",
        fields: &[("domain", DOMAIN), ("text", Kind::Bounded(1024))],
    },
    PolicyType {
        name: "SRV_RECORD",
        fields: &[
            ("domain", DOMAIN),
            ("serverDomain", DOMAIN),
            ("service", Kind::Text),
            ("protocol", Kind::Text),
            ("port", PORT),
            ("priority", PORT),
            ("weight", PORT),
        ],
    },
    PolicyType {
        name: "FORWARD_DOMAIN",
        fields: &[("domain", DOMAIN), ("ipAddress", Kind::Text)],
    },
];

/// Why the controller would refuse `body`, or `None` when it is acceptable.
///
/// A field outside the table is refused as well. The spec does not say whether
/// a controller ignores one, and a field the CLI invents is a defect either way.
pub fn violation(body: &serde_json::Value) -> Option<String> {
    let Some(object) = body.as_object() else {
        return Some("body is not an object".into());
    };
    let Some(policy) = POLICY_TYPES
        .iter()
        .find(|policy| object.get("type").and_then(|t| t.as_str()) == Some(policy.name))
    else {
        return Some(format!("unknown type {:?}", object.get("type")));
    };
    if !object.get("enabled").is_some_and(|e| e.is_boolean()) {
        return Some("enabled must be a boolean".into());
    }
    for (name, kind) in policy.fields {
        let value = object.get(*name).unwrap_or(&serde_json::Value::Null);
        let valid = match kind {
            Kind::Text => value.is_string(),
            Kind::Bounded(max) => value
                .as_str()
                .is_some_and(|s| (1..=*max).contains(&s.chars().count())),
            Kind::UpTo(max) => value.as_u64().is_some_and(|n| n <= *max),
        };
        if !valid {
            return Some(format!("{name} is {value}, expected {kind:?}"));
        }
    }
    object
        .keys()
        .find(|key| {
            !matches!(key.as_str(), "type" | "enabled")
                && !policy.fields.iter().any(|(name, _)| name == key)
        })
        .map(|key| format!("{} has no field {key}", policy.name))
}
