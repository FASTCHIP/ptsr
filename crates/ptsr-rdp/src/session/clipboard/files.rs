use super::{Cliprdr, Policy, SvcMessage, clipboard, wire};
use clipboard::files::*;
use wire::{RANGE, SIZE, word};

const REQUIRED: u32 = clipboard::CB_STREAM_FILECLIP_ENABLED | clipboard::CB_FILECLIP_NO_FILE_PATHS;

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Offered(u32),
    Inspecting,
    Confirm(String, usize),
    Receiving(MemoryFile, usize, u32),
    Streaming(ReceiveTo),
    Batch,
    Staged(usize, usize),
    Sending(Outgoing),
    Complete(MemoryFile),
}

struct ReceiveTo {
    sink: DestinationStream,
    index: usize,
    offset: usize,
    size: usize,
    kind: u32,
}
struct Part {
    input: Box<dyn std::io::Read + Send + Sync>,
    offset: usize,
    sized: bool,
}
struct Outgoing {
    parts: Vec<Part>,
    names: FileList,
    total: usize,
    acknowledged: bool,
    described: bool,
    offset: usize,
}
impl Outgoing {
    fn open(batch: Vec<StreamSource>) -> Option<Self> {
        if batch.len() > MAX_BATCH {
            return None;
        }
        let names = batch
            .iter()
            .map(|f| (f.name.clone(), f.size))
            .collect::<Vec<_>>();
        let total = checked_list(&names)?;
        let parts = batch
            .into_iter()
            .map(|f| Part {
                input: f.input,
                offset: 0,
                sized: false,
            })
            .collect();
        Some(Self {
            parts,
            names,
            total,
            acknowledged: false,
            described: false,
            offset: 0,
        })
    }
}
#[derive(Default)]
pub(super) struct Transfer {
    policy: FilePolicy,
    generation: Generation,
    phase: Phase,
    names: FileList,
    saved: Vec<usize>,
    last: Option<FileProgress>,
    ready: bool,
    negotiated: bool,
    peer_support: bool,
    // Format Data Response has no ID. Never reuse its slot before draining it.
    drain: bool,
    // Ordered SVC: consume replies to text, withdrawn offers and empty lists
    // before attributing an untagged response to the current file list.
    prior_lists: usize,
    stream: u32,
    format: u32,
}

impl Transfer {
    pub(super) fn track_lists(&mut self, count: usize) {
        if self.negotiated {
            self.prior_lists = self.prior_lists.saturating_add(count);
        }
    }

    pub(super) fn replace_outgoing(&mut self) {
        if matches!(self.phase, Phase::Sending(_)) {
            self.reset();
        }
    }

    pub(super) fn revoke_text(&mut self, text: &mut clipboard::Channel) {
        self.drain |= text.invalidate_remote_text();
    }

    fn progress(&self) -> Option<FileProgress> {
        match &self.phase {
            Phase::Sending(o) if !o.described => Some(FileProgress::Waiting(o.total)),
            Phase::Sending(o) => Some(FileProgress::Sending(o.offset, o.total)),
            Phase::Receiving(file, total, _) => {
                Some(FileProgress::Receiving(file.bytes.len(), *total))
            }
            Phase::Streaming(rx) => Some(FileProgress::Receiving(rx.offset, rx.size)),
            Phase::Idle => self.last,
            _ => None,
        }
    }

    pub(super) fn reset(&mut self) {
        self.last = matches!(
            self.phase,
            Phase::Receiving(..) | Phase::Streaming(_) | Phase::Sending(_) | Phase::Inspecting
        )
        .then_some(FileProgress::Interrupted);
        if matches!(&self.phase, Phase::Sending(out) if !out.acknowledged) {
            self.track_lists(1);
        }
        self.drain |= matches!(self.phase, Phase::Inspecting);
        self.names.clear();
        self.saved.clear();
        self.phase = Phase::Idle;
        self.generation = Generation::default();
    }

    pub(super) fn stop(&mut self) {
        self.reset();
        self.negotiated = false;
        self.policy = FilePolicy::default();
    }

    pub(super) fn blocks_text(&self) -> bool {
        self.drain || matches!(self.phase, Phase::Inspecting)
    }

    fn next_stream(&mut self) -> Option<u32> {
        self.stream = self.stream.checked_add(1)?;
        Some(self.stream)
    }

    fn receive(&mut self, body: &[u8]) -> Option<Vec<u8>> {
        if body.len() < 4 || word(body, 0) != self.stream {
            return None;
        }
        let data = &body[4..];
        if let Phase::Streaming(rx) = &mut self.phase {
            if rx.kind == SIZE {
                if data != (rx.size as u64).to_le_bytes() {
                    return None;
                }
                rx.kind = RANGE;
            } else {
                if data.len() != BLOCK.min(rx.size.checked_sub(rx.offset)?) {
                    return None;
                }
                rx.sink.write_all(data).ok()?;
                rx.offset += data.len();
                if rx.offset == rx.size {
                    rx.sink.flush().ok()?;
                    self.phase = Phase::Staged(rx.index, rx.size);
                    return None;
                }
            }
            let (index, at, size) = (rx.index, rx.offset, rx.size);
            let id = self.next_stream()?;
            return Some(wire::indexed(index, id, RANGE, at, BLOCK.min(size - at)));
        }
        let Phase::Receiving(mut file, size, kind) = std::mem::take(&mut self.phase) else {
            return None;
        };
        if kind == SIZE {
            if data != (size as u64).to_le_bytes() {
                return None;
            }
        } else {
            if data.len() != BLOCK.min(size - file.bytes.len()) {
                return None;
            }
            file.bytes.extend(data);
            if file.bytes.len() == size {
                self.phase = Phase::Complete(file);
                return None;
            }
        }
        let offset = file.bytes.len();
        let id = self.next_stream()?;
        self.phase = Phase::Receiving(file, size, RANGE);
        Some(wire::request(id, RANGE, offset, BLOCK.min(size - offset)))
    }

    fn serve(&mut self, body: &[u8]) -> Option<Vec<u8>> {
        let Phase::Sending(out) = &mut self.phase else {
            return None;
        };
        if !out.described || body.len() != 24 || word(body, 16) != 0 {
            return None;
        }
        let id = word(body, 0);
        let index = word(body, 4) as usize;
        let part = out.parts.get_mut(index)?;
        let size = out.names.get(index)?.1;
        let at = word(body, 12) as usize;
        let count = word(body, 20) as usize;
        match word(body, 8) {
            SIZE if !part.sized && part.offset == 0 && at == 0 && count == 8 => {
                part.sized = true;
                Some(wire::response(id, Some(&(size as u64).to_le_bytes())))
            }
            RANGE if at == part.offset && (1..=BLOCK).contains(&count) && at < size => {
                let mut data = vec![0; count.min(size - at)];
                part.input.read_exact(&mut data).ok()?;
                part.offset += data.len();
                out.offset += data.len();
                let done = out.offset == out.total;
                let total = out.total;
                if done {
                    self.reset();
                    self.last = Some(FileProgress::Served(total));
                }
                Some(wire::response(id, Some(&data)))
            }
            _ => None,
        }
    }
    fn offer(&mut self, batch: Vec<StreamSource>) -> Option<Vec<u8>> {
        if self.format >= 0xffff {
            return None;
        }
        let outgoing = Outgoing::open(batch)?;
        self.reset();
        self.format = (self.format + 1).max(0xc000);
        self.phase = Phase::Sending(outgoing);
        Some(wire::list(self.format))
    }
}

impl Cliprdr {
    pub(crate) fn for_session(text: Policy, panel: Option<FileLink>) -> Option<Self> {
        let policy = panel.as_ref().map(FileLink::policy).unwrap_or_default();
        if !text.advertised() && !policy.enabled() {
            return None;
        }
        let mut channel = Self::with_files(text, policy);
        channel.panel = panel;
        Some(channel)
    }

    pub(crate) fn poll_panel(&mut self, cancel_only: bool) -> Vec<SvcMessage> {
        let Some(panel) = &mut self.panel else {
            return vec![];
        };
        if !panel.policy().enabled() {
            self.stop_files();
            return vec![];
        }
        let cmd = panel.decision(cancel_only);
        if cancel_only && cmd.is_none() {
            return vec![];
        }
        let mut collected = None;
        let mut messages = vec![];
        if let Some(cmd) = cmd {
            if matches!(cmd.action, FileAction::Collect) {
                collected = self.take_file(&cmd.generation);
            } else if let Some(out) = self.file_command(cmd) {
                messages = out;
            }
        }
        let view = self.file_view();
        if let Some(panel) = &mut self.panel {
            panel.publish_progress(view, collected, self.files.progress());
        }
        messages
    }

    pub fn with_files(text: Policy, policy: FilePolicy) -> Self {
        let mut channel = Self::new(text);
        channel.files.policy = policy;
        channel
    }

    pub fn stop_files(&mut self) {
        self.panel = None;
        self.files.stop();
    }

    pub fn file_view(&self) -> Option<FileView> {
        let t = &self.files;
        if !t.negotiated {
            return None;
        }
        let state = match &t.phase {
            Phase::Idle => FileState::Idle,
            Phase::Offered(_) => FileState::Offered,
            Phase::Inspecting => FileState::Inspecting,
            Phase::Confirm(name, size) => FileState::Confirm {
                name: name.clone(),
                size: *size,
            },
            Phase::Receiving(..) | Phase::Streaming(_) => FileState::Receiving,
            Phase::Batch => FileState::Batch(
                t.names
                    .iter()
                    .enumerate()
                    .map(|(i, (n, s))| (n.clone(), if t.saved.contains(&i) { 0 } else { *s }))
                    .collect(),
            ),
            Phase::Staged(index, size) => FileState::Staged {
                index: *index,
                size: *size,
            },
            Phase::Sending(_) => FileState::Sending,
            Phase::Complete(_) => FileState::Complete,
        };
        Some(FileView {
            generation: t.generation.clone(),
            policy: t.policy,
            state,
        })
    }

    pub fn take_file(&mut self, generation: &Generation) -> Option<MemoryFile> {
        let t = &mut self.files;
        if generation != &t.generation || !matches!(t.phase, Phase::Complete(_)) {
            return None;
        }
        let Phase::Complete(file) = std::mem::take(&mut t.phase) else {
            return None;
        };
        t.reset();
        Some(file)
    }

    /// None rejects a stale or unauthorized decision. Some(empty) is local cancellation.
    pub fn file_command(&mut self, cmd: FileCommand) -> Option<Vec<SvcMessage>> {
        let t = &mut self.files;
        if !t.negotiated || t.generation != cmd.generation {
            return None;
        }
        let pdu = match cmd.action {
            FileAction::Cancel => {
                let announced = matches!(t.phase, Phase::Sending(_));
                t.reset();
                t.last = None;
                if !announced {
                    return Some(vec![]);
                }
                t.track_lists(1);
                clipboard::format_list(&[])
            }
            FileAction::Offer(file) if t.policy.send && matches!(t.phase, Phase::Idle) => {
                if !valid(&file.name, file.bytes.len()) || t.format >= 0xffff {
                    return None;
                }
                let size = file.bytes.len();
                let packet = t.offer(vec![StreamSource {
                    name: file.name,
                    size,
                    input: Box::new(std::io::Cursor::new(file.bytes)),
                }])?;
                self.inner.withdraw();
                packet
            }
            FileAction::Share(files) if t.policy.send && matches!(t.phase, Phase::Idle) => {
                let packet = t.offer(files)?;
                self.inner.withdraw();
                packet
            }
            FileAction::ReceiveTo { index, sink } if t.policy.receive => {
                let size = match &t.phase {
                    Phase::Confirm(_, size) if index == 0 => *size,
                    Phase::Batch => t.names.get(index)?.1,
                    _ => return None,
                };
                if t.saved.contains(&index) {
                    return None;
                }
                let id = t.next_stream()?;
                t.phase = Phase::Streaming(ReceiveTo {
                    index,
                    size,
                    sink,
                    offset: 0,
                    kind: SIZE,
                });
                wire::indexed(index, id, SIZE, 0, 8)
            }
            FileAction::Saved => {
                let Phase::Staged(index, _) = t.phase else {
                    return None;
                };
                t.saved.push(index);
                if t.saved.len() == t.names.len() {
                    t.reset();
                } else {
                    t.phase = Phase::Batch;
                    t.generation = Generation::default();
                }
                return Some(vec![]);
            }
            FileAction::Inspect if t.policy.receive && !t.drain && !self.inner.awaiting_reply() => {
                let Phase::Offered(id) = t.phase else {
                    return None;
                };
                t.phase = Phase::Inspecting;
                wire::packet(4, 0, &id.to_le_bytes())
            }
            FileAction::Accept if t.policy.receive => {
                let Phase::Confirm(ref name, size) = t.phase else {
                    return None;
                };
                if size > LIMIT {
                    return None;
                }
                let file = MemoryFile {
                    name: name.clone(),
                    bytes: Vec::new(),
                };
                let id = t.next_stream()?;
                t.phase = Phase::Receiving(file, size, SIZE);
                wire::request(id, SIZE, 0, 8)
            }
            _ => return None,
        };
        Some(vec![SvcMessage::from(pdu)])
    }

    pub(super) fn dispatch(&mut self, p: &[u8]) -> Vec<Vec<u8>> {
        let t = &mut self.files;
        if !t.policy.enabled() && !t.ready && !self.inner.policy().advertised() {
            return self.inner.on_message(p);
        }
        if p.len() < 8 || word(p, 4) as usize != p.len() - 8 {
            t.reset();
            return vec![];
        }
        let kind = u16::from_le_bytes([p[0], p[1]]);
        let flags = u16::from_le_bytes([p[2], p[3]]);
        let body = &p[8..];
        match kind {
            7 if t.policy.enabled() => {
                if t.ready {
                    t.stop();
                    return vec![];
                }
                t.peer_support = false;
                if flags == 0
                    && let Ok(clipboard::Msg::Capabilities(sets)) = clipboard::decode(p)
                {
                    let mut general = sets.iter().filter_map(clipboard::CapSet::general_flags);
                    t.peer_support = matches!(general.next(), Some((2, f)) if f & REQUIRED == REQUIRED)
                        && general.next().is_none();
                }
                self.inner.on_message(p)
            }
            1 if !t.ready && body.is_empty() && flags <= 1 => {
                t.ready = true;
                t.negotiated = t.policy.enabled() && t.peer_support;
                let mut out = self.inner.on_message(p);
                if t.policy.enabled() {
                    let bits = if t.negotiated { REQUIRED } else { 0 };
                    let caps = clipboard::CapSet::general(2, bits);
                    let reply = clipboard::capabilities(&[caps]);
                    if out.is_empty() {
                        out.push(reply);
                    } else {
                        out[0] = reply;
                    }
                }
                t.track_lists(out.len().saturating_sub(1));
                out
            }
            2 if t.negotiated => {
                t.reset();
                t.revoke_text(&mut self.inner);
                if !matches!(flags, 0 | 4) || body.len() > 256 * 36 {
                    return vec![clipboard::format_list_response(false)];
                }
                if flags == 4
                    && let Some(id) = wire::format(body)
                {
                    if t.policy.receive {
                        self.inner.withdraw();
                        t.phase = Phase::Offered(id);
                    }
                    return vec![clipboard::format_list_response(t.policy.receive)];
                }
                if t.drain || !self.inner.policy().to_local {
                    return vec![clipboard::format_list_response(false)];
                }
                self.inner.on_message(p)
            }
            2 if t.drain => vec![clipboard::format_list_response(false)],
            3 if t.prior_lists > 0 => {
                if matches!(flags, 1 | 2) && body.is_empty() {
                    t.prior_lists -= 1;
                }
                vec![]
            }
            3 => {
                let Phase::Sending(out) = &mut t.phase else {
                    return self.inner.on_message(p);
                };
                let accepted = flags == 1 && body.is_empty() && !out.acknowledged;
                out.acknowledged = true;
                if !accepted {
                    t.reset();
                }
                vec![]
            }
            4 if t.negotiated && (body.len() != 4 || word(body, 0) != clipboard::FORMAT_TEXT) => {
                if flags == 0
                    && body.len() == 4
                    && word(body, 0) == t.format
                    && let Phase::Sending(out) = &mut t.phase
                    && out.acknowledged
                    && !out.described
                {
                    out.described = true;
                    return vec![wire::descriptors(&out.names)];
                }
                vec![clipboard::format_data_response(false, &[])]
            }
            5 if t.drain => {
                t.drain = false;
                vec![]
            }
            5 if matches!(t.phase, Phase::Inspecting) => {
                t.phase = Phase::Idle;
                if flags == 1
                    && let Some(names) = wire::metadata_list(body)
                {
                    t.phase = match names.as_slice() {
                        [(name, size)] => Phase::Confirm(name.clone(), *size),
                        _ => Phase::Batch,
                    };
                    t.names = names;
                } else {
                    t.reset();
                    t.last = Some(FileProgress::Interrupted);
                }
                vec![]
            }
            5 if !self.inner.awaiting_reply() => vec![],
            8 => {
                if flags == 0
                    && let Some(reply) = t.serve(body)
                {
                    return vec![reply];
                }
                if matches!(t.phase, Phase::Sending(_)) {
                    t.reset();
                }
                if body.len() < 4 {
                    return vec![];
                }
                vec![wire::response(word(body, 0), None)]
            }
            9 => {
                if matches!(t.phase, Phase::Receiving(..) | Phase::Streaming(_)) {
                    // IDs increase without wrapping; a retired response (even
                    // FAIL) cannot belong to this request.
                    if body.len() >= 4 && (1..t.stream).contains(&word(body, 0)) {
                        return vec![];
                    }
                    if flags == 1
                        && let Some(req) = t.receive(body)
                    {
                        return vec![req];
                    }
                    if !matches!(t.phase, Phase::Complete(_) | Phase::Staged(..)) {
                        t.reset();
                        t.last = Some(FileProgress::Interrupted);
                    }
                }
                vec![]
            }
            _ => self.inner.on_message(p),
        }
    }
}
