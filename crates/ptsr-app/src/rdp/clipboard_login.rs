use crate::{LoginGrant, PaneId, ProfileMeta, Protocol, Requested};
use ptsr_model::rdp::clipboard::files::FileLink;

/// The ordinary checked opening still owns queue admission and cancellation.
/// Only its immediate predecessor can add a non-persistent, single-attempt link.
pub(crate) fn bind(
    prior: Option<(PaneId, ProfileMeta, FileLink)>,
    pane: PaneId,
    target: ProfileMeta,
) -> Requested {
    if let Some((id, exact, link)) = prior
        && id == pane
        && target.protocol == Protocol::Rdp
        && exact == target
        && link.policy().enabled()
    {
        return Requested::RdpOnce(target, LoginGrant::FileClip(link));
    }
    Requested::Confirmed(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ptsr_model::rdp::clipboard::files::{FilePolicy, file_pair};

    #[test]
    fn file_clip_only_exact_live_checked_opening() {
        use ptsr_model::Command;
        use ptsr_model::command_queue::{Delivery, channel};
        let target = crate::audio_headless::profile();
        let policy = FilePolicy {
            send: true,
            receive: false,
        };
        let (_panel, link) = file_pair(policy).unwrap();
        let (tx, queue) = channel(2);
        tx.send(Command::PrepareFileClip {
            pane: 1,
            target: target.clone(),
            link,
        })
        .unwrap();
        tx.send(Command::ConnectChecked {
            pane: 1,
            target: target.clone(),
            cols: 80,
            rows: 24,
        })
        .unwrap();
        let Delivery::Command(Command::PrepareFileClip {
            pane,
            target: exact,
            link,
        }) = queue.recv()
        else {
            panic!("missing one-shot link");
        };
        let prior = Some((pane, exact, link));
        let Delivery::Command(Command::ConnectChecked {
            pane, target: to, ..
        }) = queue.recv()
        else {
            panic!("missing checked opening");
        };
        let req = bind(prior, pane, to);
        let (_, grant) = req.resolve(vec![target.clone()]).unwrap();
        assert!(matches!(grant, Some(LoginGrant::FileClip(_))));
        let (_other, link) = file_pair(policy).unwrap();
        let req = bind(Some((1, target.clone(), link)), 2, target.clone());
        assert!(matches!(req, Requested::Confirmed(_)));
        let (panel, link) = file_pair(policy).unwrap();
        drop(panel);
        let req = bind(Some((1, target.clone(), link)), 1, target.clone());
        assert!(matches!(req, Requested::Confirmed(_)));
        let (_panel, link) = file_pair(policy).unwrap();
        let req = bind(Some((1, target.clone(), link)), 1, target.clone());
        let mut changed = target;
        changed.name.push('!');
        assert!(req.resolve(vec![changed]).is_err());
    }
}
