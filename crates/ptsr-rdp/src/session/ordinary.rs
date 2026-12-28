//! A local certificate check is distinct from an explicitly authorized OS session.
//! There is deliberately no conversion to CardLogin (Restricted Admin),
//! SecretText, Trusted (rustls) or a reader grant. The check cannot sign in.
use ironrdp_connector::sspi::credssp::windows_card::{CardSlot, Presence, ordinary as native};
use ptsr_model::rdp::card::{CertificateCheck, Slot};

#[derive(Debug, PartialEq, Eq)]
pub enum Blocker {
    Cancelled,
    PackageUnavailable,
    CardChanged,
    CertificateUnavailable,
    DelegationUnavailable,
}

/// Consume the exact local check issued by the UI. All native objects stay on
/// the calling thread, including when a system dialog outlives its receiver.
pub fn check(request: CertificateCheck, stop: impl Fn() -> bool) -> Blocker {
    let cancelled = || stop() || !request.live();
    let (host, port, user) = request.destination();
    inspect(
        &cancelled,
        native::tsssp_installed,
        || {
            let cards = CardSlot::present().ok()?;
            let row = unique_insertion(
                request.insertion(),
                cards.iter().map(|card| (card.name(), card.generation())),
            )?;
            cards[row].watch().ok()
        },
        Presence::current,
        |watch| native::select(host, port, user, watch, &cancelled).map_err(|_| ()),
    )
}

fn unique_insertion<'a>(
    expected: &Slot,
    rows: impl Iterator<Item = (&'a str, u32)>,
) -> Option<usize> {
    let mut matched = None;
    for (index, (name, generation)) in rows.enumerate() {
        if name.eq_ignore_ascii_case(expected.name()) {
            if matched.is_some() || name != expected.name() || generation != expected.generation() {
                return None;
            }
            matched = Some(index);
        }
    }
    matched
}

fn inspect<W, C>(
    cancelled: &dyn Fn() -> bool,
    installed: impl FnOnce() -> bool,
    watch: impl FnOnce() -> Option<W>,
    current: impl Fn(&W) -> bool,
    select: impl FnOnce(&W) -> Result<Option<C>, ()>,
) -> Blocker {
    if cancelled() {
        return Blocker::Cancelled;
    }
    if !installed() {
        return Blocker::PackageUnavailable;
    }
    if cancelled() {
        return Blocker::Cancelled;
    }
    let Some(watch) = watch() else {
        return Blocker::CardChanged;
    };
    if !current(&watch) {
        return Blocker::CardChanged;
    }
    if cancelled() {
        return Blocker::Cancelled;
    }
    let selected = select(&watch);
    if cancelled() {
        return Blocker::Cancelled;
    }
    if !current(&watch) {
        return Blocker::CardChanged;
    }
    match selected {
        Err(()) => Blocker::CertificateUnavailable,
        Ok(None) => Blocker::Cancelled,
        // PCCERT_CONTEXT is not a documented SPNEGO submission buffer. Also,
        // a rustls Candidate cannot authorize TLS inside a TSSSP context.
        // Refuse BEFORE acquiring credentials or dialing; drop the selection.
        Ok(Some(_certificate)) => Blocker::DelegationUnavailable,
    }
}

/// Distinct from the local picker and from the Restricted Admin route. The
/// native module owns the socket, Windows dialog and complete TLS/CredSSP stack.
/// Neither a password nor a PC/SC grant crosses this interface.
pub fn windows_session(
    permit: ptsr_model::rdp::card::WindowsSession,
    cancelled: impl Fn() -> bool,
    login: impl FnMut(),
) -> Result<(), WindowsFailure> {
    use ironrdp_connector::sspi::credssp::windows_card::activex;
    if !permit.ready() || cancelled() {
        return Err(WindowsFailure::Cancelled);
    }
    let (host, port, user) = permit.destination();
    activex::run(
        host,
        port,
        user,
        true,
        || permit.live() && !cancelled(),
        login,
    )
}
pub use ironrdp_connector::sspi::credssp::windows_card::activex::Failure as WindowsFailure;

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn other_reader_new_generation_and_ambiguous_snapshot_are_rejected() {
        let local = Slot::new("Reader A", 3).unwrap();
        for rows in [
            vec![],
            vec![("Reader B", 3)],
            vec![("Reader A", 4)],
            vec![("Reader A", 3), ("Reader A", 3)],
            vec![("Reader A", 3), ("reader a", 4)],
        ] {
            assert_eq!(unique_insertion(&local, rows.into_iter()), None);
        }
        let rows = [("Reader B", 3), ("Reader A", 3)];
        assert_eq!(unique_insertion(&local, rows.into_iter()), Some(1));
    }

    #[test]
    fn stopped_missing_package_or_absent_card_never_opens_a_prompt() {
        let calls = Cell::new(0);
        let mut packages = 0;
        for (closed, installed, present, why) in [
            (true, true, true, Blocker::Cancelled),
            (false, false, true, Blocker::PackageUnavailable),
            (false, true, false, Blocker::CardChanged),
        ] {
            assert_eq!(
                inspect::<_, ()>(
                    &|| closed,
                    || {
                        packages += 1;
                        installed
                    },
                    || {
                        calls.set(calls.get() + 1);
                        Some(present)
                    },
                    |p| *p,
                    |_| panic!("unexpected certificate prompt"),
                ),
                why
            );
        }
        assert_eq!((packages, calls.get()), (2, 1));
    }

    #[test]
    fn cancel_removal_and_even_a_local_selection_all_end_in_refusal() {
        struct Guard<'a>(&'a Cell<bool>);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }
        for (closed, removed, expected) in [
            (true, false, Blocker::Cancelled),
            (false, true, Blocker::CardChanged),
            (false, false, Blocker::DelegationUnavailable),
        ] {
            let cancelled = Cell::new(false);
            let dropped = Cell::new(false);
            let result = inspect(
                &|| cancelled.get(),
                || true,
                || Some(Cell::new(true)),
                Cell::get,
                |present| {
                    cancelled.set(closed);
                    present.set(!removed);
                    Ok(Some(Guard(&dropped)))
                },
            );
            assert_eq!(result, expected);
            assert!(dropped.get());
        }
        for (reply, expected) in [
            (Err(()), Blocker::CertificateUnavailable),
            (Ok(None), Blocker::Cancelled),
        ] {
            assert_eq!(
                inspect::<_, ()>(&|| false, || true, || Some(()), |_| true, |_| reply),
                expected
            );
        }
    }
}
