use super::SCRIPT;
use crate::print::system::combined;
use std::sync::Arc;

// Treat the fixed text as data. A strict queue double exposes only the
// properties/methods used here that exist on the coordinator's .NET type.
#[test]
fn queue_member_contract() {
    let members = [
        "Name",
        "FullName",
        "QueuePort",
        "QueueDriver",
        "Refresh",
        "IsOffline",
        "IsPaused",
        "IsInError",
        "GetJob",
        "GetPrintJobInfoCollection",
    ];
    for prefix in ["$q.", "$queue."] {
        for suffix in SCRIPT.split(prefix).skip(1) {
            let member = suffix
                .split(|c: char| !c.is_ascii_alphanumeric())
                .next()
                .unwrap();
            assert!(members.contains(&member), "unsupported member: {member}");
        }
    }
    assert!(SCRIPT.contains("Set-StrictMode -Version Latest"));
    assert!(SCRIPT.contains("[System.Printing.EnumeratedPrintQueueTypes[]]@('Local')"));
    assert!(SCRIPT.contains("$server.GetPrintQueues($types)"));
    assert!(SCRIPT.contains("[string]::Equals($name,$q.FullName,[StringComparison]::Ordinal)"));
    assert!(SCRIPT.contains("$key = LocalKey $q"));
    let (_, refresh) = SCRIPT.split_once("$queue.Refresh()").unwrap();
    assert!(refresh.trim_start().starts_with("$now = LocalKey $queue"));
}

#[derive(Clone, Copy)]
struct Snapshot {
    name: &'static str,
    full: Option<&'static str>,
    port: Option<&'static str>,
    driver: Option<&'static str>,
}

impl Snapshot {
    fn key(self) -> Option<String> {
        let name = self.name;
        if name.trim().is_empty() || self.full? != name {
            return None;
        }
        Some(format!("{name}\t{}\t{}", self.port?, self.driver?))
    }
}

// Simulate enumeration and a later refresh at the service boundary. The
// production Rust catalog and probe still have to reject unsafe or changed keys.
#[test]
fn local_queue_refresh() {
    let local = Snapshot {
        name: "Lab",
        full: Some("Lab"),
        port: Some("USB002"),
        driver: Some("HP LaserJet"),
    };
    let catalog = |before: Snapshot, after: Snapshot| {
        let service = move |request: String| {
            if request == "list\n" {
                return before.key();
            }
            assert_eq!(request, format!("probe\t{}\n", before.key()?));
            Some(format!("ready\t{}", after.key()?))
        };
        combined(None, Arc::new(service)).catalog()
    };
    for driver in [
        "HP LaserJet",
        "HP Universal Printing PCL 6",
        "Microsoft IPP Class Driver",
    ] {
        let valid = Snapshot {
            driver: Some(driver),
            ..local
        };
        let queues = catalog(valid, valid);
        assert_eq!(queues.queues().len(), 1);
        assert!(queues.queues()[0].probe().is_ok());
    }
    for invalid in [
        Snapshot {
            name: "",
            full: Some(""),
            ..local
        },
        Snapshot {
            full: None,
            ..local
        },
        Snapshot {
            full: Some("lab"),
            ..local
        },
        Snapshot {
            full: Some(r"\\remote\Lab"),
            ..local
        },
        Snapshot {
            port: None,
            ..local
        },
        Snapshot {
            port: Some("FILE:"),
            ..local
        },
        Snapshot {
            driver: None,
            ..local
        },
        Snapshot {
            driver: Some("hp laserjet"),
            ..local
        },
    ] {
        assert!(catalog(invalid, local).queues().is_empty());
        assert!(catalog(local, invalid).queues()[0].probe().is_err());
    }
    let moved = Snapshot {
        port: Some("USB003"),
        ..local
    };
    assert!(catalog(local, moved).queues()[0].probe().is_err());
}
