//! Runs sequences of real commands against a controller that keeps state, and
//! checks what the controller holds afterwards.

mod contract;
mod drift;
mod twin;

use serde_json::{Value, json};
use twin::ControllerTwin;

fn a_record(domain: &str, address: &str) -> Value {
    json!({
        "type": "A_RECORD", "enabled": true, "domain": domain,
        "ipv4Address": address, "ttlSeconds": 300
    })
}

fn forward_domain() -> Value {
    json!({
        "type": "FORWARD_DOMAIN", "enabled": true,
        "domain": "corp.example.com", "ipAddress": "192.0.2.53"
    })
}

fn lan() -> Value {
    json!({
        "_id": "net-1", "name": "LAN", "purpose": "corporate", "vlan": 10,
        "ip_subnet": "192.0.2.1/24", "enabled": true,
        "dhcpd_enabled": true, "dhcpd_start": "192.0.2.100", "dhcpd_stop": "192.0.2.200",
        "dhcpd_dns_enabled": false,
        "dhcpd_dns_1": "", "dhcpd_dns_2": "", "dhcpd_dns_3": "", "dhcpd_dns_4": "",
        "future_field": {"nested": [1, 2]}
    })
}

#[tokio::test]
async fn a_dns_record_can_be_created_changed_and_deleted() {
    let twin = ControllerTwin::start().await;
    twin.seed_policy(a_record("other.example.com", "192.0.2.99"));
    twin.seed_policy(forward_domain());
    let before = twin.policies();

    let created = twin.ok(&["dns", "create", "nas.example.com", "192.0.2.10"]);
    let shown = twin.ok(&["dns", "show", "nas.example.com"]);
    assert_eq!(shown["id"], created["id"]);
    assert_eq!(shown["value"], "192.0.2.10");
    assert_eq!(shown["ttl"], 14400);

    twin.ok(&["dns", "update", "nas.example.com", "--value", "192.0.2.11"]);
    twin.ok(&[
        "dns",
        "update",
        "nas.example.com",
        "--name",
        "files.example.com",
    ]);
    let id = created["id"].as_str().unwrap();
    let renamed = twin.ok(&["dns", "show", id]);
    assert_eq!(renamed["name"], "files.example.com");
    assert_eq!(renamed["value"], "192.0.2.11", "the rename keeps the value");
    assert_eq!(twin.fails(&["dns", "show", "nas.example.com"]), "not_found");

    twin.ok(&["dns", "delete", "files.example.com"]);
    assert_eq!(twin.fails(&["dns", "delete", id]), "not_found");
    assert_eq!(twin.policies(), before, "other records are untouched");
}

/// An update sends the whole record, so a field it forgets to carry over is
/// lost. Every type the CLI can write is created disabled, checked field by
/// field, then changed one flag at a time with everything else kept.
#[tokio::test]
async fn updating_one_field_keeps_the_rest_for_every_record_type() {
    let cases: [(&str, &[&str], Value); 6] = [
        (
            "a.example.com",
            &["192.0.2.10", "--type", "A", "--ttl", "60"],
            json!({"type": "A_RECORD", "ipv4Address": "192.0.2.10", "ttlSeconds": 60}),
        ),
        (
            "b.example.com",
            &["2001:db8::1", "--type", "AAAA", "--ttl", "0"],
            json!({"type": "AAAA_RECORD", "ipv6Address": "2001:db8::1", "ttlSeconds": 0}),
        ),
        (
            "c.example.com",
            &["nas.example.com", "--type", "CNAME", "--ttl", "604800"],
            json!({
                "type": "CNAME_RECORD", "targetDomain": "nas.example.com", "ttlSeconds": 604800
            }),
        ),
        (
            "d.example.com",
            &["mail.example.com", "--type", "MX", "--priority", "0"],
            json!({"type": "MX_RECORD", "mailServerDomain": "mail.example.com", "priority": 0}),
        ),
        (
            "e.example.com",
            &["ends with a dot.", "--type", "TXT"],
            json!({"type": "TXT_RECORD", "text": "ends with a dot."}),
        ),
        (
            "_ldap._tcp.example.com",
            &[
                "dir.example.com",
                "--type",
                "SRV",
                "--priority",
                "10",
                "--weight",
                "20",
                "--port",
                "389",
            ],
            json!({
                "type": "SRV_RECORD", "service": "_ldap", "protocol": "_tcp",
                "serverDomain": "dir.example.com", "priority": 10, "weight": 20, "port": 389
            }),
        ),
    ];
    let twin = ControllerTwin::start().await;
    for (name, args, mut expected) in cases {
        let created = twin.ok(&[&["dns", "create", "--disabled", name], args].concat());
        let id = created["id"].as_str().unwrap();
        expected["id"] = id.into();
        expected["metadata"] = json!({"origin": "USER_DEFINED"});
        expected["domain"] = name.trim_start_matches("_ldap._tcp.").into();
        expected["enabled"] = false.into();
        assert_eq!(twin.policies().pop().unwrap(), expected, "create {name}");

        let renamed = name.replace("example.com", "example.net");
        twin.ok(&["dns", "update", id, "--name", &renamed]);
        expected["domain"] = renamed.trim_start_matches("_ldap._tcp.").into();
        assert_eq!(twin.policies().pop().unwrap(), expected, "rename {name}");

        twin.ok(&["dns", "update", id, "--enabled"]);
        expected["enabled"] = true.into();
        assert_eq!(twin.policies().pop().unwrap(), expected, "enable {name}");
    }
    assert_eq!(twin.policies().len(), 6);
}

/// The controller serves at most 200 policies per request.
#[tokio::test]
async fn a_dns_record_past_the_first_page_can_be_changed_and_deleted() {
    let twin = ControllerTwin::start().await;
    for n in 0..401 {
        twin.seed_policy(a_record(&format!("host-{n}.example.com"), "192.0.2.10"));
    }
    assert_eq!(twin.ok(&["dns", "list", "--limit", "500"])["total"], 401);

    twin.ok(&[
        "dns",
        "update",
        "host-400.example.com",
        "--value",
        "192.0.2.77",
    ]);
    let policies = twin.policies();
    let changed: Vec<&Value> = policies
        .iter()
        .filter(|policy| policy["ipv4Address"] == "192.0.2.77")
        .map(|policy| &policy["domain"])
        .collect();
    assert_eq!(changed, ["host-400.example.com"]);

    twin.ok(&["dns", "delete", "host-400.example.com"]);
    assert_eq!(twin.policies(), policies[..400]);
}

#[tokio::test]
async fn a_dns_write_the_controller_refuses_is_reported_and_changes_nothing() {
    let twin = ControllerTwin::start().await;
    let existing = twin.seed_policy(a_record("nas.example.com", "192.0.2.10"));
    let before = twin.policies();
    let long_name = format!("{}.example.com", "a".repeat(120));

    for args in [
        &[
            "dns",
            "create",
            "x.example.com",
            "192.0.2.1",
            "--ttl",
            "86401",
        ][..],
        &["dns", "create", &long_name, "192.0.2.1"],
        &["dns", "update", &existing, "--ttl", "86401"],
    ] {
        assert_eq!(twin.fails(args), "client_error", "{args:?}");
        assert_eq!(twin.policies(), before, "{args:?}");
    }
}

#[tokio::test]
async fn an_ambiguous_name_deletes_nothing_until_an_id_picks_one() {
    let twin = ControllerTwin::start().await;
    twin.ok(&["dns", "create", "nas.example.com", "192.0.2.10"]);
    let second = twin.ok(&["dns", "create", "nas.example.com", "192.0.2.11"]);

    assert_eq!(
        twin.fails(&["dns", "delete", "nas.example.com"]),
        "conflict"
    );
    assert_eq!(twin.policies().len(), 2);

    twin.ok(&["dns", "delete", second["id"].as_str().unwrap()]);
    assert_eq!(
        twin.ok(&["dns", "show", "nas.example.com"])["value"],
        "192.0.2.10",
        "the name is unambiguous again"
    );
}

#[tokio::test]
async fn network_dns_can_be_set_shortened_and_returned_to_auto() {
    let twin = ControllerTwin::start().await;
    twin.seed_network(lan());
    let guest = json!({"_id": "net-2", "name": "Guest", "dhcpd_enabled": true});
    twin.seed_network(guest.clone());

    let two = ["networks", "set-dns", "LAN", "192.0.2.53", "198.51.100.53"];
    assert_eq!(twin.ok(&two)["changed"], true);
    assert_eq!(twin.ok(&two)["changed"], false);
    assert_eq!(
        twin.writes().len(),
        1,
        "an unchanged setting is not written"
    );

    twin.ok(&["networks", "set-dns", "LAN", "198.51.100.53"]);
    let shown = twin.ok(&["networks", "show", "LAN"]);
    assert_eq!(shown["dns_servers"], json!(["198.51.100.53"]));

    twin.ok(&["networks", "set-dns", "LAN", "--auto"]);
    assert_eq!(twin.networks(), [lan(), guest], "back where it started");
}

#[tokio::test]
async fn changing_a_fixed_ip_keeps_the_name_given_earlier() {
    let twin = ControllerTwin::start().await;
    let printer = json!({
        "_id": "user-1", "mac": "aa:bb:cc:dd:ee:01", "hostname": "printer",
        "noted": false, "use_fixedip": false
    });
    let phone = json!({"_id": "user-2", "mac": "aa:bb:cc:dd:ee:02"});
    twin.seed_user(printer.clone());
    twin.seed_user(phone.clone());

    let set = ["clients", "set-fixed-ip", "AA-BB-CC-DD-EE-01"];
    twin.ok(&[&set[..], &["192.0.2.20", "--name", "Printer"]].concat());
    twin.ok(&[&set[..], &["192.0.2.21"]].concat());

    let mut expected = printer;
    expected["name"] = "Printer".into();
    expected["noted"] = true.into();
    expected["use_fixedip"] = true.into();
    expected["fixed_ip"] = "192.0.2.21".into();
    assert_eq!(twin.users(), [expected, phone]);
    let shown = twin.ok(&["clients", "show", "aa:bb:cc:dd:ee:01"]);
    assert_eq!(shown["name"], "Printer");
}
