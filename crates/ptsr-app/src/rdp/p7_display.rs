use super::{Login, Protocol, Stops, Store};
use ptsr_model::rdp::display::{Grid, Plan, Scale};
use ptsr_model::rdp::{Options, Resolution};
use ptsr_model::{PasswordChange, ProfileDraft};
use std::sync::Arc;

#[test]
fn quad_book_reopen_login_and_revoke() {
    // Keep the entire synthetic store inside the isolated build target.
    let exe = std::env::current_exe().unwrap();
    let book = tempfile::Builder::new()
        .prefix("p7-display-")
        .tempdir_in(exe.parent().unwrap())
        .unwrap();
    let open = || Store::open(book.path()).unwrap();
    let plan = Plan::new(Grid::Quad, 3, Scale::ALL).unwrap();
    let selected = Resolution::FullHd.with_plan(plan);
    let mut draft = ProfileDraft {
        id: None,
        name: "Quad".into(),
        protocol: Protocol::Rdp,
        host: "127.0.0.1".into(),
        port: 3389,
        username: "qa".into(),
        folder: "Display".into(),
        icon: None,
        gateway: None,
        tags: vec![],
        resolution: selected,
        rdp_options: Options {
            dual_monitor: true,
            ..Default::default()
        },
    };
    let saved = open()
        .save_profile(draft.clone(), PasswordChange::Clear)
        .unwrap();
    let mut store = open();
    let snapshot = store.snapshot();
    assert_eq!(snapshot.profiles.as_slice(), std::slice::from_ref(&saved));
    assert!(snapshot.accounts.is_empty());
    let loaded = snapshot.profiles.into_iter().next().unwrap();
    assert_eq!(loaded.resolution, selected);
    assert_eq!(loaded.rdp_options, draft.rdp_options);
    assert!(!loaded.has_password);
    let mut login = Login::new(&store, loaded, Arc::new(Stops::default())).unwrap();
    login.refresh(&store).unwrap();
    assert!(login.profile.rdp_options.dual_monitor);
    assert_eq!(login.profile.resolution, selected);
    assert!(login.disk.is_none());

    draft.id = Some(saved.id);
    draft.resolution = Resolution::FullHd;
    draft.rdp_options = Options::default();
    let revoked = store
        .save_profile(draft.clone(), PasswordChange::Keep)
        .unwrap();
    drop(store);
    let mut store = open();
    assert_eq!(store.snapshot().profiles, [revoked]);
    login.refresh(&store).unwrap();
    assert_eq!(login.profile.resolution, Resolution::FullHd);
    assert_eq!(login.profile.rdp_options, Options::default());

    draft.resolution = selected;
    draft.rdp_options.dual_monitor = true;
    store.save_profile(draft, PasswordChange::Keep).unwrap();
    drop(store);
    let store = open();
    login.refresh(&store).unwrap();
    assert!(!login.profile.rdp_options.dual_monitor);
    let fresh = store.snapshot().profiles.remove(0);
    let mut next = Login::new(&store, fresh, Arc::new(Stops::default())).unwrap();
    next.refresh(&store).unwrap();
    assert_eq!(next.profile.resolution, selected);
    assert!(next.profile.rdp_options.dual_monitor);
    drop(store);

    // Negative control: reject a bad primary in a complete book, not just an enum.
    let path = book.path().join("profiles-v1.json");
    let mut data: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let fields = &mut data["profiles"][0]["fields"];
    assert_eq!(fields["rdp_options"]["dual_monitor"], true);
    let wire = &mut fields["resolution"]["Displays"];
    assert_eq!(wire["single"], "FullHd");
    assert_eq!(wire["plan"]["grid"], "Quad");
    assert_eq!(wire["plan"]["primary"], 3);
    assert_eq!(
        wire["plan"]["scales"],
        serde_json::json!(["Native", "Medium", "Large", "Double"])
    );
    wire["plan"]["primary"] = serde_json::json!(4);
    std::fs::write(&path, serde_json::to_vec(&data).unwrap()).unwrap();
    assert!(matches!(
        Store::open(book.path()),
        Err(ptsr_profiles::Error::InvalidStore)
    ));
    data["profiles"][0]["fields"]["resolution"]["Displays"]["plan"]["primary"] =
        serde_json::json!(3);
    std::fs::write(path, serde_json::to_vec(&data).unwrap()).unwrap();
    assert_eq!(open().snapshot().profiles[0].resolution, selected);
}

#[test]
fn custom_layout_profile_store_and_json_validation() {
    let exe = std::env::current_exe().unwrap();
    let book = tempfile::Builder::new()
        .prefix("p7-custom-")
        .tempdir_in(exe.parent().unwrap())
        .unwrap();
    let quad = Plan::new(Grid::Quad, 3, Scale::ALL).unwrap().layout();
    let custom = quad.remove(1).unwrap().swap_identities(2, 3).unwrap();
    let selected = Resolution::FullHd.with_layout(custom);
    let draft = ProfileDraft {
        id: None,
        name: "L-shape".into(),
        protocol: Protocol::Rdp,
        host: "127.0.0.1".into(),
        port: 3389,
        username: "qa".into(),
        folder: "Display".into(),
        icon: None,
        gateway: None,
        tags: vec![],
        resolution: selected,
        rdp_options: Options {
            dual_monitor: true,
            ..Default::default()
        },
    };
    let saved = Store::open(book.path())
        .unwrap()
        .save_profile(draft, PasswordChange::Clear)
        .unwrap();
    assert_eq!(saved.resolution.layout(), custom);
    let store = Store::open(book.path()).unwrap();
    let loaded = store.snapshot().profiles.remove(0);
    assert_eq!(loaded.resolution, selected);
    assert_eq!(loaded.resolution.layout(), custom);
    assert_eq!(loaded.resolution.layout().size(), quad.size());
    assert_eq!(loaded.resolution.layout().at(100, 100), None);
    let mut json: serde_json::Value = serde_json::to_value(selected).unwrap();
    assert_eq!(
        json["Displays"]["layout"]["panels"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    let restored: Resolution = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(restored, selected);
    // Invalid custom layouts are rejected by the wire deserializer itself.
    json["Displays"]["layout"]["panels"][0]["primary"] = serde_json::Value::Bool(true);
    json["Displays"]["layout"]["panels"][1]["primary"] = serde_json::Value::Bool(true);
    assert!(serde_json::from_value::<Resolution>(json).is_err());
}
