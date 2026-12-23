//! Headless event/render boundary only. No transport is represented by this fixture.
use super::{
    tests::{fixture, frame, has_text, inspect},
    *,
};
use egui::{FullOutput, Pos2, Rect, accesskit};
use ptsr_model::rdp::{Nla, NlaPackage, Screen};
use std::sync::Arc;

fn node<'a>(
    output: &'a FullOutput,
    name: &str,
) -> Option<(accesskit::NodeId, &'a accesskit::Node)> {
    output
        .platform_output
        .accesskit_update
        .as_ref()?
        .nodes
        .iter()
        .find(|(_, n)| n.label() == Some(name))
        .map(|(id, n)| (*id, n))
}

fn image_rect(output: &FullOutput) -> Option<Rect> {
    let (_, img) = node(output, "Удалённый рабочий стол")?;
    assert_eq!(img.role(), accesskit::Role::Image);
    let rect = img.bounds()?;
    Some(Rect::from_min_max(
        Pos2::new(rect.x0 as f32, rect.y0 as f32),
        Pos2::new(rect.x1 as f32, rect.y1 as f32),
    ))
}

fn has_color(output: &FullOutput, rgb: [u8; 3]) -> bool {
    output.textures_delta.set.iter().any(|(_, delta)| {
        matches!(&delta.image, egui::ImageData::Color(pixels) if {
            let pixels = pixels.as_raw();
            pixels.as_chunks::<4>().0.iter().any(|p| p[..3] == rgb)
        })
    })
}

fn solid(width: u16, height: u16, rgb: [u8; 3]) -> Vec<u8> {
    (0..usize::from(width) * usize::from(height))
        .flat_map(|_| [rgb[0], rgb[1], rgb[2], 255])
        .collect()
}

fn rdp_fixture() -> (
    PtsrApp,
    egui::Context,
    Sender<Event>,
    Receiver<Command>,
    PaneId,
) {
    let (mut app, tx, commands) = fixture();
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    frame(&mut app, &ctx, 0.0, vec![]);
    {
        let profile = &mut app.ws.snapshot.profiles[0];
        profile.protocol = Protocol::Rdp;
        profile.port = Protocol::Rdp.default_port();
        profile.has_password = false;
        profile.username = "qa@LAB.INVALID".into();
        profile.rdp_options.nla = Nla::KerberosOnly { kdc_port: 1088 };
    }
    app.pick_profile("ssh-1", true);
    commands.try_recv().unwrap();
    let pane = app.ws.active.unwrap();
    (app, ctx, tx, commands, pane)
}

#[test]
fn nla_badge_does_not_move_consent_controls_when_confirmation_expires() {
    use super::tests::{click_at, label};
    use crate::rdp_delivery::{Direction, Sample};
    use ptsr_model::rdp::clipboard::Policy;

    for (lang, package, status, unknown, send, stop) in [
        (
            Language::Ru,
            NlaPackage::Kerberos,
            "NLA / CredSSP: согласован Kerberos",
            "NLA / CredSSP: неизвестно",
            "Отправить текст",
            "Остановить обмен текстом",
        ),
        (
            Language::En,
            NlaPackage::Ntlm,
            "NLA / CredSSP: NTLM negotiated",
            "NLA / CredSSP: unknown",
            "Send text",
            "Stop text sharing",
        ),
    ] {
        let (mut app, ctx, tx, _commands, pane) = rdp_fixture();
        app.ws.snapshot.settings.language = lang;
        let owner = Arc::new(package);
        tx.send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
        tx.send(Event::RdpScreen {
            pane,
            screen: Screen::activated(&owner),
        })
        .unwrap();
        tx.send(Event::RdpTextAccess {
            pane,
            policy: Policy {
                to_remote: true,
                to_local: true,
            },
            ready: true,
        })
        .unwrap();
        let sample = || Sample::Text("sample".into());
        let mut inbox = app
            .offer_rdp_sample(pane, Direction::ToSession, sample())
            .unwrap();
        let active = frame(&mut app, &ctx, 0.1, vec![]);
        assert!(has_text(&active, status));
        assert!(inbox.receive(&mut app, 0, 6).is_none());
        click_at(&mut app, &ctx, 0.2, label(&active, send));
        assert_eq!(inbox.receive(&mut app, 0, 6).unwrap().accepted, 6);
        assert!(inbox.take() == Some(sample()));
        let before = frame(&mut app, &ctx, 0.3, vec![]);
        drop(owner);
        let after = frame(&mut app, &ctx, 0.4, vec![]);
        assert!(has_text(&after, unknown));
        assert_eq!(label(&before, stop), label(&after, stop));
    }
}

#[test]
fn stale_screen_never_replaces_current_surface_after_owner_exits() {
    let (mut app, ctx, tx, _commands, pane) = rdp_fixture();
    let old_rgb = [7, 201, 99];
    let new_rgb = [9, 17, 222];
    let old_owner = Arc::new(NlaPackage::Kerberos);
    let old = Screen::activated(&old_owner);
    assert!(old.update(96, 64, &solid(96, 64, old_rgb)));
    tx.send(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    })
    .unwrap();
    tx.send(Event::RdpScreen {
        pane,
        screen: old.clone(),
    })
    .unwrap();
    let shown = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(image_rect(&shown).is_some());
    assert!(has_color(&shown, old_rgb));

    tx.send(Event::State {
        pane,
        stage: Stage::Connecting,
        message: String::new(),
    })
    .unwrap();
    let detached = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(image_rect(&detached).is_none());

    drop(old_owner);
    assert!(old.activation_expired());
    tx.send(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    })
    .unwrap();
    let gap = frame(&mut app, &ctx, 0.3, vec![]);
    assert!(image_rect(&gap).is_none());
    assert!(has_text(&gap, "NLA / CredSSP: неизвестно"));
    tx.send(Event::RdpScreen {
        pane,
        screen: old.clone(),
    })
    .unwrap();
    let stale = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(
        image_rect(&stale).is_none(),
        "an expired owner's queued screen must not attach"
    );
    assert!(!has_color(&stale, old_rgb));
    assert!(has_text(&stale, "NLA / CredSSP: неизвестно"));

    let new_owner = Arc::new(NlaPackage::Kerberos);
    let new = Screen::activated(&new_owner);
    assert!(new.update(96, 64, &solid(96, 64, new_rgb)));
    tx.send(Event::RdpScreen {
        pane,
        screen: new.clone(),
    })
    .unwrap();
    let current = frame(&mut app, &ctx, 0.5, vec![]);
    assert!(image_rect(&current).is_some());
    assert!(has_color(&current, new_rgb));
    assert!(has_text(&current, "NLA / CredSSP: согласован Kerberos"));

    // The old queued screen arriving after the new one must not detach it.
    tx.send(Event::RdpScreen { pane, screen: old }).unwrap();
    let preserved = frame(&mut app, &ctx, 0.6, vec![]);
    assert!(image_rect(&preserved).is_some());
    assert!(!has_color(&preserved, old_rgb));
    assert!(has_text(&preserved, "NLA / CredSSP: согласован Kerberos"));
    drop(new_owner);
}

#[test]
fn badge_tracks_only_current_activation_and_shows_unknown_during_gap() {
    let (mut app, tx, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    {
        let profile = &mut app.ws.snapshot.profiles[0];
        profile.protocol = Protocol::Rdp;
        profile.port = Protocol::Rdp.default_port();
        profile.has_password = false;
        profile.rdp_options.nla = Nla::Ntlm;
    }
    app.pick_profile("ssh-1", true);
    commands.try_recv().unwrap();
    let pane = app.ws.active.unwrap();
    let state = |stage| {
        tx.send(Event::State {
            pane,
            stage,
            message: String::new(),
        })
        .unwrap();
    };
    let attach = |package: &Arc<NlaPackage>| {
        tx.send(Event::RdpScreen {
            pane,
            screen: Screen::activated(package),
        })
        .unwrap();
    };
    let krb = Arc::new(NlaPackage::Kerberos);
    let ntlm = Arc::new(NlaPackage::Ntlm);

    // A screen event before Connected is ignored; no mechanism is claimed.
    state(Stage::Authenticating);
    attach(&ntlm);
    let early = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(!has_text(&early, "NLA / CredSSP"));

    // Connected and RdpScreen are separate events: the gap is honestly unknown.
    state(Stage::Connected);
    let gap = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&gap, "NLA / CredSSP: неизвестно"));

    attach(&krb);
    tx.send(Event::RdpMessage {
        pane,
        message: "resize".into(),
    })
    .unwrap();
    let ru = frame(&mut app, &ctx, 0.3, vec![]);
    assert!(has_text(&ru, "NLA / CredSSP: согласован Kerberos"));
    app.ws.snapshot.settings.language = Language::En;
    let en = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(has_text(&en, "NLA / CredSSP: Kerberos negotiated"));

    // A finished owner no longer vouches for a queued or retained screen.
    drop(krb);
    let lost = frame(&mut app, &ctx, 0.5, vec![]);
    assert!(has_text(&lost, "NLA / CredSSP: unknown"));

    state(Stage::Connecting);
    let retry = frame(&mut app, &ctx, 0.6, vec![]);
    assert!(!has_text(&retry, "NLA / CredSSP"));
    state(Stage::Connected);
    let gap = frame(&mut app, &ctx, 0.7, vec![]);
    assert!(has_text(&gap, "NLA / CredSSP: unknown"));
    attach(&ntlm);
    let fresh = frame(&mut app, &ctx, 0.8, vec![]);
    assert!(has_text(&fresh, "NLA / CredSSP: NTLM negotiated"));
    assert!(!has_text(&fresh, "Kerberos"));
    app.ws.snapshot.settings.language = Language::Ru;
    let ru = frame(&mut app, &ctx, 0.9, vec![]);
    assert!(has_text(&ru, "NLA / CredSSP: согласован NTLM"));
    state(Stage::Failed);
    attach(&ntlm);
    let failed = frame(&mut app, &ctx, 1.0, vec![]);
    assert!(!has_text(&failed, "NLA / CredSSP"));
}

#[test]
fn nla_badge_follows_two_panes_across_reactivation() {
    for (lang, unknown, kerberos, ntlm) in [
        (
            Language::Ru,
            "неизвестно",
            "согласован Kerberos",
            "согласован NTLM",
        ),
        (
            Language::En,
            "unknown",
            "Kerberos negotiated",
            "NTLM negotiated",
        ),
    ] {
        let (mut app, tx, _commands) = fixture();
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, 0.0, vec![]);
        app.ws.snapshot.settings.language = lang;
        {
            let profile = &mut app.ws.snapshot.profiles[0];
            profile.protocol = Protocol::Rdp;
            profile.port = Protocol::Rdp.default_port();
            profile.has_password = false;
            profile.username = "qa@LAB.INVALID".into();
            profile.rdp_options.nla = Nla::KerberosOnly { kdc_port: 1088 };
        }
        let mut other = app.ws.snapshot.profiles[0].clone();
        other.id = "second".into();
        other.rdp_options.nla = Nla::Ntlm;
        app.ws.snapshot.profiles.push(other);
        app.pick_profile("ssh-1", true);
        let a = app.ws.active.unwrap();
        app.pick_profile("second", true);
        let b = app.ws.active.unwrap();
        assert_ne!(a, b);

        let state = |pane, stage| {
            tx.send(Event::State {
                pane,
                stage,
                message: String::new(),
            })
            .unwrap();
        };
        let attach = |pane, screen| tx.send(Event::RdpScreen { pane, screen }).unwrap();
        let mut time = 0.0;
        let mut check = |pane, expected: Option<&str>| {
            app.ws.focus(pane);
            time += 0.1;
            let output = frame(&mut app, &ctx, time, vec![]);
            let labels = inspect(&output)
                .0
                .into_iter()
                .filter_map(|(text, _)| text.strip_prefix("NLA / CredSSP: ").map(str::to_owned))
                .collect::<Vec<_>>();
            assert_eq!(
                labels,
                expected.into_iter().collect::<Vec<_>>(),
                "{pane} at {time}"
            );
        };

        state(a, Stage::Authenticating);
        check(a, None);
        let peer = Arc::new(NlaPackage::Ntlm);
        state(b, Stage::Connected);
        attach(b, Screen::activated(&peer));
        check(b, Some(ntlm));
        state(a, Stage::Connected);
        check(a, Some(unknown));

        let first = Arc::new(NlaPackage::Kerberos);
        let old = Screen::activated(&first);
        attach(a, old.clone());
        check(a, Some(kerberos));
        check(b, Some(ntlm));

        // The owner exits before the retry event reaches the UI.
        drop(first);
        check(a, Some(unknown));
        state(a, Stage::Connecting);
        check(a, None);
        check(b, Some(ntlm));
        state(a, Stage::Connected);
        check(a, Some(unknown));
        let next = Arc::new(NlaPackage::Kerberos);
        attach(a, old);
        check(a, Some(unknown));
        attach(a, Screen::activated(&next));
        check(a, Some(kerberos));
        check(b, Some(ntlm));
        drop(peer);
        state(b, Stage::Closed);
        check(b, None);
        check(a, Some(kerberos));
    }
}
