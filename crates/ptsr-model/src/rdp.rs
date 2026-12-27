//! Graphical sessions have a separate input type and a one-slot, non-serializable screen.
pub mod audio;

/// One exact login. These non-cloneable capability endpoints never enter a profile.
#[derive(Default)]
pub struct SessionResources {
    pub files: Option<clipboard::files::FileLink>,
    pub print: Option<(std::sync::mpsc::SyncSender<Vec<u8>>, PrintStageSender)>,
    pub playback: Option<audio::Permit>,
    pub capture: Option<audio::Permit>,
    pub card: Option<card::Grant>,
    pub allow_drive: bool,
    pub allow_text: bool,
}
pub mod card;
pub mod clipboard;
pub mod display;
pub mod file;
pub mod gateway;
pub mod metrics;
pub mod peripheral;
pub mod rdpdr;
pub mod reconnect;
use std::sync::{Arc, Mutex, mpsc};

/// Lifecycle of the one-shot PRN1 channel, reported by the RDP worker to the
/// pane that granted it. The UI must not infer these stages from the absence
/// or presence of a job: negotiation, device confirmation, assembly, receipt
/// and terminal failures are separate facts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PrintStage {
    /// Waiting for server capabilities and the device reply.
    #[default]
    Negotiating,
    /// The server confirmed the printer device; waiting for CREATE.
    Confirmed,
    /// CREATE was accepted; WRITE data is being assembled.
    Receiving,
    /// The complete job was handed to the pane's receiver.
    Received,
    /// The server capability set did not offer printer redirection. The grant
    /// is kept in case a later capability set in the same handshake has it.
    CapabilityMissing,
    /// Negotiation continued without PRN1. This grant cannot be recovered.
    Unsupported,
    /// The server explicitly refused the printer device.
    Refused,
    /// The pane withdrew the grant before the job was delivered.
    Revoked,
    /// The server broke the job after CREATE (bad shape, limit, reset).
    Aborted,
    /// The pane receiver refused the complete job.
    DeliveryFailed,
}

/// A single PRN1 grant has one producer. Progress can be dropped, but cannot
/// occupy the slot reserved for the reason the receiver stopped without a job.
pub struct PrintStageSender {
    progress: mpsc::SyncSender<PrintStage>,
    stopped: mpsc::SyncSender<PrintStage>,
}

pub struct PrintStageReceiver {
    progress: mpsc::Receiver<PrintStage>,
    stopped: mpsc::Receiver<PrintStage>,
}

const PRINT_PROGRESS_CAPACITY: usize = 16;

pub fn print_stages() -> (PrintStageSender, PrintStageReceiver) {
    let (progress, updates) = mpsc::sync_channel(PRINT_PROGRESS_CAPACITY);
    let (stopped, reason) = mpsc::sync_channel(1);
    (
        PrintStageSender { progress, stopped },
        PrintStageReceiver {
            progress: updates,
            stopped: reason,
        },
    )
}

impl PrintStageSender {
    pub fn try_send(&self, stage: PrintStage) -> Result<(), mpsc::TrySendError<PrintStage>> {
        use PrintStage::*;
        match stage {
            Unsupported | Refused | Revoked | Aborted | DeliveryFailed => {
                self.stopped.try_send(stage)
            }
            Negotiating | Confirmed | Receiving | Received | CapabilityMissing => {
                self.progress.try_send(stage)
            }
        }
    }
}

impl PrintStageReceiver {
    pub fn latest_progress(&self) -> Option<PrintStage> {
        self.progress
            .try_iter()
            .take(PRINT_PROGRESS_CAPACITY)
            .last()
    }

    pub fn take_stop_reason(&self) -> Option<PrintStage> {
        self.stopped.try_recv().ok()
    }
}

/// One writer per login. No audio bytes or history cross into the UI.
#[derive(Default)]
pub struct SoundFeed(Arc<SoundMeter>);

#[derive(Default)]
pub struct SoundMeter {
    frames: std::sync::atomic::AtomicU64,
    left: std::sync::atomic::AtomicU16,
    right: std::sync::atomic::AtomicU16,
}

impl SoundFeed {
    pub fn meter(&self) -> std::sync::Weak<SoundMeter> {
        Arc::downgrade(&self.0)
    }

    /// Publish cumulative peaks for a complete block without waiting on the UI.
    pub fn add(&mut self, frames: u64, left: u16, right: u16) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        let Some(total) = self.0.frames.load(SeqCst).checked_add(frames) else {
            return false;
        };
        if frames == 0 || total == u64::MAX {
            return false;
        }
        // The strictly increasing count also versions the pair of peak values.
        self.0.frames.store(u64::MAX, SeqCst);
        self.0.left.fetch_max(left, SeqCst);
        self.0.right.fetch_max(right, SeqCst);
        self.0.frames.store(total, SeqCst);
        true
    }
}

impl SoundMeter {
    /// Skip a concurrent update rather than mixing two blocks or spinning.
    pub fn reading(&self) -> Option<(u64, u16, u16)> {
        use std::sync::atomic::Ordering::SeqCst;
        let count = self.frames.load(SeqCst);
        let peaks = (count, self.left.load(SeqCst), self.right.load(SeqCst));
        (count != u64::MAX && count == self.frames.load(SeqCst)).then_some(peaks)
    }
}

/// Local drive consent, separate from portable profile settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveAccess {
    WritableFolder,
    ReadOnlyFolder,
    SingleFile,
}

/// DOS name advertised for the one directory explicitly granted to an RDP profile.
pub const RDP_SHARE_DOS_NAME: &str = "P:";

/// Explicit NLA package policy. Nothing is negotiated implicitly for an old profile.
#[derive(
    Copy, Clone, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum Nla {
    /// A legacy profile without a package grant: ask even when a password is stored.
    #[default]
    ConfirmNtlm,
    /// The user explicitly selected NTLM.
    Ntlm,
    /// Kerberos only, against the explicitly approved local KDC endpoint.
    KerberosOnly { kdc_port: u16 },
    /// Explicit system KDC selection. Never inferred from a local KDC grant.
    SystemKerberosOnly,
}

impl Nla {
    pub fn requires_kerberos(self) -> bool {
        matches!(self, Self::KerberosOnly { .. } | Self::SystemKerberosOnly)
    }

    /// Both Kerberos routes need a DNS FQDN and UPN; local KDC also needs a port.
    /// NTLM modes do not acquire these constraints here; their consent is separate.
    pub fn valid_for(self, host: &str, user: &str) -> bool {
        if !self.requires_kerberos() {
            return true;
        }
        let dns = |s: &str| {
            s.len() <= 253
                && s.contains('.')
                && s.rsplit('.')
                    .next()
                    .is_some_and(|label| label.bytes().any(|b| b.is_ascii_alphabetic()))
                && s.split('.').all(|label| {
                    (1..=63).contains(&label.len())
                        && !label.starts_with('-')
                        && !label.ends_with('-')
                        && label
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
        };
        !matches!(self, Self::KerberosOnly { kdc_port: 0 })
            && dns(host)
            && user.split_once('@').is_some_and(|(name, realm)| {
                !name.is_empty()
                    && !name.contains(['\\', '/'])
                    && !name.chars().any(|c| c.is_control() || c.is_whitespace())
                    && dns(realm)
            })
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Options {
    /// Authentication package choice. Saved profiles from older builds load as ConfirmNtlm.
    pub nla: Nla,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rd_gateway: Option<gateway::Gateway>,
    pub strict_name: bool,
    /// Opt in to virtual monitors. Legacy profiles request a horizontal pair.
    pub dual_monitor: bool,
    /// Presets override the six manual effects only when previewed or requested.
    #[serde(skip_serializing_if = "LinkProfile::is_manual")]
    pub link: LinkProfile,
    pub wallpaper: bool,
    pub dragging: bool,
    pub animations: bool,
    pub styles: bool,
    pub smoothing: bool,
    pub composition: bool,
    pub depth: Depth,
    /// Текстовый канал буфера обмена: по умолчанию выключен в обе стороны.
    pub clipboard: clipboard::Policy,
}
#[derive(
    Copy, Clone, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum Depth {
    #[default]
    Auto,
    Bpp16,
    Bpp24,
    Bpp32,
}

#[derive(
    Copy, Clone, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum LinkProfile {
    #[default]
    Manual,
    Low,
    Lan,
}
impl LinkProfile {
    fn is_manual(&self) -> bool {
        *self == Self::Manual
    }
}
impl Options {
    /// Resolve the request on a copy, keeping the saved manual preferences intact.
    #[must_use]
    pub fn effective(self) -> Self {
        let enabled = match self.link {
            LinkProfile::Manual => return self,
            LinkProfile::Low => false,
            LinkProfile::Lan => true,
        };
        Self {
            wallpaper: enabled,
            dragging: enabled,
            animations: enabled,
            styles: enabled,
            smoothing: enabled,
            composition: enabled,
            ..self
        }
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}
impl Default for Options {
    fn default() -> Self {
        Self {
            nla: Nla::default(),
            rd_gateway: None,
            strict_name: false,
            dual_monitor: false,
            link: LinkProfile::Manual,
            wallpaper: true,
            dragging: false,
            animations: false,
            styles: true,
            smoothing: true,
            composition: false,
            depth: Depth::Auto,
            clipboard: clipboard::Policy::default(),
        }
    }
}

#[derive(
    Default, Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum Resolution {
    #[default]
    #[serde(rename = "1024x768")]
    Standard,
    #[serde(rename = "1280x720")]
    Hd,
    #[serde(rename = "1280x1024")]
    Sxga,
    #[serde(rename = "1600x900")]
    HdPlus,
    #[serde(rename = "1920x1080")]
    FullHd,
    Displays(display::Selection),
}
impl Resolution {
    pub const ALL: [Self; 5] = [
        Self::Standard,
        Self::Hd,
        Self::Sxga,
        Self::HdPlus,
        Self::FullHd,
    ];
    pub fn size(self) -> (u16, u16) {
        match self {
            Self::Standard => (1024, 768),
            Self::Hd => (1280, 720),
            Self::Sxga => (1280, 1024),
            Self::HdPlus => (1600, 900),
            Self::FullHd => (1920, 1080),
            Self::Displays(_) => self.single().size(),
        }
    }
    pub fn label(self) -> String {
        let (w, h) = self.size();
        format!("{w} × {h}")
    }
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Input {
    Key {
        code: u8,
        extended: bool,
        down: bool,
    },
    Unicode {
        unit: u16,
        down: bool,
    },
    Move {
        x: u16,
        y: u16,
    },
    Button {
        which: Button,
        down: bool,
        x: u16,
        y: u16,
    },
    Wheel {
        horizontal: bool,
        delta: i16,
        x: u16,
        y: u16,
    },
}
/// The mechanism actually confirmed by SSPI for the active login, never a profile setting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NlaPackage {
    Ntlm,
    Kerberos,
}

/// Keep the latest complete desktop. The consumer drains accumulated damage,
/// not a queue of intermediate screenshots. Coordinates are inclusive.
#[derive(Clone)]
pub struct Screen(
    Arc<Mutex<Surface>>,
    u64,
    Option<std::sync::Weak<NlaPackage>>,
);

impl Default for Screen {
    fn default() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self(
            Arc::new(Mutex::new(Surface::default())),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            None,
        )
    }
}

/// Identity of one attached screen. A monotonic generation lets a queued
/// command remember the surface it was formed for without keeping that
/// framebuffer alive, and without reusing an identity after free.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ScreenId(u64, u64);

pub enum DisplayAction {
    Input(Vec<Input>),
    Resize { width: u16, height: u16 },
    Layout(LayoutSelection),
}

/// A live edit names panels, not the pixels of the frame where it was chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutEdit {
    /// Replace the grid, using the confirmed canvas at the time of dispatch.
    Single,
    Primary(u8),
    Swap(u8, u8),
    Remove(u8),
}

impl LayoutEdit {
    pub fn apply(self, layout: display::Layout) -> Result<display::Layout, display::LayoutError> {
        match self {
            Self::Single => {
                let (w, h) = layout.size();
                Ok(display::Layout::single(w, h))
            }
            Self::Primary(id) => layout.with_primary(id),
            Self::Swap(a, b) => layout.swap_identities(a, b),
            Self::Remove(id) => layout.remove(id),
        }
    }
}

/// A selection and the viewport observed in the same frame are one decision.
/// Rounded panel edges must not become the basis of a later pending resize.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayoutSelection {
    pub basis: display::Layout,
    pub viewport: Option<(u16, u16)>,
    pub edit: Option<LayoutEdit>,
}

impl LayoutSelection {
    /// A one-panel selection is relative in size but names no old panel.
    /// Like an absolute preset it retires the previous panel identities.
    pub fn replaces_grid(self) -> bool {
        matches!(self.edit, None | Some(LayoutEdit::Single))
    }

    pub fn relative(current: display::Layout, edit: LayoutEdit) -> Option<Self> {
        Some(Self {
            basis: edit.apply(current).ok()?,
            viewport: None,
            edit: Some(edit),
        })
    }

    pub fn target(self) -> display::Layout {
        self.viewport
            .and_then(|(w, h)| self.basis.resize_to(w, h).ok())
            .unwrap_or(self.basis)
    }

    pub fn command(self, pane: crate::PaneId, screen: ScreenId) -> crate::Command {
        crate::Command::RdpDisplay {
            pane,
            screen,
            action: DisplayAction::Layout(self),
        }
    }
}

impl From<display::Layout> for LayoutSelection {
    fn from(basis: display::Layout) -> Self {
        Self {
            basis,
            viewport: None,
            edit: None,
        }
    }
}

#[derive(Default)]
struct Surface {
    frame: Option<Frame>,
    dirty: Vec<Region>,
    layout: Option<display::Layout>,
    generation: u64,
}

type Region = [u16; 4];
const MAX_REGIONS: usize = 16;

fn pixels([l, t, r, b]: Region) -> usize {
    usize::from(r - l + 1) * usize::from(b - t + 1)
}

impl Surface {
    // Merge cheap gaps, but don't send the whole screen for changes in opposite corners.
    // Bound both the number of texture calls and their combined payload per drain.
    fn mark(&mut self, mut area: Region, full: Region) {
        let mut i = 0;
        while i < self.dirty.len() {
            let [l, t, r, b] = self.dirty[i];
            let merged = [
                l.min(area[0]),
                t.min(area[1]),
                r.max(area[2]),
                b.max(area[3]),
            ];
            if merged == self.dirty[i] {
                return;
            }
            // Up to 4 KiB of extra RGBA is cheaper than many tiny uploads.
            if pixels(merged) <= pixels(area) + pixels(self.dirty[i]) + 1024 {
                self.dirty.swap_remove(i);
                area = merged;
                i = 0;
            } else {
                i += 1;
            }
        }
        if self.dirty.len() >= MAX_REGIONS
            || (!self.dirty.is_empty()
                && pixels(area) + self.dirty.iter().copied().map(pixels).sum::<usize>()
                    >= pixels(full))
        {
            for [l, t, r, b] in self.dirty.drain(..) {
                area = [
                    l.min(area[0]),
                    t.min(area[1]),
                    r.max(area[2]),
                    b.max(area[3]),
                ];
            }
        }
        self.dirty.push(area);
    }
}
#[derive(Clone)]
pub struct Frame {
    pub width: u16,
    pub height: u16,
    pub rgba: Box<[u8]>,
}
impl Frame {
    pub fn valid_size(w: u16, h: u16) -> bool {
        (1..=2048).contains(&w) && (1..=1536).contains(&h)
    }
}
pub type Damage = ((u16, u16), [usize; 2], Frame);
impl Screen {
    /// Only the active session owns the strong package reference. A queued screen
    /// or a retained framebuffer must not keep a finished login's mechanism alive.
    pub fn activated(package: &Arc<NlaPackage>) -> Self {
        let Self(surface, id, _) = Self::default();
        Self(surface, id, Some(Arc::downgrade(package)))
    }

    /// The mechanism confirmed for this screen's owner, if that owner is still alive.
    pub fn nla_package(&self) -> Option<NlaPackage> {
        self.2
            .as_ref()
            .and_then(|package| package.upgrade())
            .map(|package| *package)
    }

    /// A scoped screen never becomes attachable again after its owner exited.
    /// An unscoped `Screen::default()` (legacy tests only) is not stale.
    pub fn activation_expired(&self) -> bool {
        self.2
            .as_ref()
            .is_some_and(|package| package.upgrade().is_none())
    }

    pub fn same_session(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub fn id(&self) -> ScreenId {
        let generation = self
            .0
            .lock()
            .map(|slot| slot.generation)
            .unwrap_or_default();
        ScreenId(self.1, generation)
    }

    pub fn generation(&self) -> u64 {
        self.0
            .lock()
            .map(|slot| slot.generation)
            .unwrap_or_default()
    }

    pub fn layout(&self) -> Option<display::Layout> {
        self.0.lock().ok()?.layout
    }

    /// Install the confirmed topology and invalidate every old pixel. Any
    /// reactivation calls this even when the new size equals the old one, so
    /// old operations, textures and partial regions cannot cross the boundary.
    pub fn replace_layout(&self, layout: display::Layout) -> Option<u64> {
        let mut slot = self.0.lock().ok()?;
        slot.layout = Some(layout);
        slot.generation = slot.generation.wrapping_add(1);
        slot.frame = None;
        slot.dirty.clear();
        Some(slot.generation)
    }

    /// Map a canvas pixel to panel identity + panel-local pixel. Internal
    /// holes return None; generation versions the contract for D1.
    pub fn display_point(&self, canvas_x: u16, canvas_y: u16) -> Option<display::DisplayPoint> {
        let slot = self.0.lock().ok()?;
        let layout = slot.layout?;
        let point = layout.at(canvas_x, canvas_y)?;
        Some(display::DisplayPoint {
            generation: slot.generation,
            panel: point.panel,
            x: point.x,
            y: point.y,
            canvas_x: point.canvas_x,
            canvas_y: point.canvas_y,
        })
    }

    /// Clamp a stale held pointer to a current confirmed panel, including when
    /// a gap opened where the pointer used to be.
    pub fn clamp_point(&self, canvas_x: u16, canvas_y: u16) -> Option<(u16, u16)> {
        let slot = self.0.lock().ok()?;
        if let Some(layout) = slot.layout {
            let point = layout.clamp_to_panel(canvas_x, canvas_y)?;
            return Some((point.canvas_x, point.canvas_y));
        }
        let frame = slot.frame.as_ref()?;
        Some((
            canvas_x.min(frame.width - 1),
            canvas_y.min(frame.height - 1),
        ))
    }

    /// Observe the latest decoder size without consuming pending damage.
    pub fn dimensions(&self) -> Option<(u16, u16)> {
        let slot = self.0.lock().ok()?;
        let frame = slot.frame.as_ref()?;
        Some((frame.width, frame.height))
    }

    pub fn update(&self, w: u16, h: u16, rgba: &[u8]) -> bool {
        if !Frame::valid_size(w, h) || rgba.len() != usize::from(w) * usize::from(h) * 4 {
            return false;
        }
        let Ok(mut slot) = self.0.lock() else {
            return false;
        };
        if slot.layout.is_some_and(|layout| layout.size() != (w, h)) {
            return false;
        }
        slot.frame = Some(Frame {
            width: w,
            height: h,
            rgba: rgba.into(),
        });
        slot.dirty.clear();
        slot.dirty.push([0, 0, w - 1, h - 1]);
        true
    }
    /// Copy only changed decoder RGB, ignoring the unused high byte.
    pub fn paint(&self, w: u16, h: u16, src: &[u8], area: [u16; 4]) -> Option<bool> {
        self.paint_for(&self.id(), w, h, src, area)
    }

    pub fn paint_for(
        &self,
        expected: &ScreenId,
        w: u16,
        h: u16,
        src: &[u8],
        area: [u16; 4],
    ) -> Option<bool> {
        let stride = usize::from(w) * 4;
        if !Frame::valid_size(w, h) || src.len() != stride * usize::from(h) {
            return None;
        }
        let mut slot = self.0.lock().ok()?;
        if expected.1 != slot.generation || expected.0 != self.1 {
            return Some(false);
        }
        if slot.layout.is_some_and(|layout| layout.size() != (w, h)) {
            return None;
        }
        let full = [0, 0, w - 1, h - 1];
        let fresh = slot
            .frame
            .as_ref()
            .is_none_or(|f| (f.width, f.height) != (w, h));
        if fresh {
            // Pending bounds belong to the old surface, which may have been larger.
            slot.dirty.clear();
            slot.frame = Some(Frame {
                width: w,
                height: h,
                rgba: vec![255; src.len()].into(),
            });
        }
        let [l, t, r, b] = area;
        let bounds = if fresh || l > r || t > b || r >= w || b >= h {
            full
        } else {
            area
        };
        let [l, t, r, b] = bounds;
        let dst = &mut slot.frame.as_mut()?.rgba;
        let mut changed = fresh;
        for y in t..=b {
            let start = usize::from(y) * stride + usize::from(l) * 4;
            let end = start + usize::from(r - l + 1) * 4;
            for (out, pixel) in dst[start..end]
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src[start..end].as_chunks::<4>().0)
            {
                if out[..3] != pixel[..3] || out[3] != 255 {
                    *out = [pixel[0], pixel[1], pixel[2], 255];
                    changed = true;
                }
            }
        }
        if changed {
            slot.mark(bounds, full);
        }
        Some(changed)
    }
    pub fn take(&self) -> Option<Frame> {
        let mut slot = self.0.lock().ok()?;
        if slot.dirty.is_empty() {
            return None;
        }
        slot.dirty.clear();
        slot.frame.clone()
    }
    /// Drain all pending regions from the same frame before releasing the lock.
    pub fn take_damage(&self, texture: Option<(u16, u16)>) -> Vec<Damage> {
        self.take_damage_for(&self.id(), texture)
    }

    pub fn take_damage_for(&self, expected: &ScreenId, texture: Option<(u16, u16)>) -> Vec<Damage> {
        let Ok(mut slot) = self.0.lock() else {
            return Vec::new();
        };
        if expected.1 != slot.generation || expected.0 != self.1 {
            return Vec::new();
        }
        let Surface { frame, dirty, .. } = &mut *slot;
        let Some(f) = frame.as_ref() else {
            return Vec::new();
        };
        if dirty.is_empty() {
            return Vec::new();
        }
        let size = (f.width, f.height);
        if texture != Some(size) || dirty.as_slice() == [[0, 0, f.width - 1, f.height - 1]] {
            dirty.clear();
            return vec![(size, [0, 0], f.clone())];
        }
        dirty
            .drain(..)
            .map(|[l, t, r, b]| {
                let width = r - l + 1;
                let height = b - t + 1;
                let len = usize::from(width) * 4;
                let mut buf = Vec::with_capacity(len * usize::from(height));
                for y in t..=b {
                    let off = (usize::from(y) * usize::from(f.width) + usize::from(l)) * 4;
                    buf.extend_from_slice(&f.rgba[off..off + len]);
                }
                (
                    size,
                    [usize::from(l), usize::from(t)],
                    Frame {
                        width,
                        height,
                        rgba: buf.into(),
                    },
                )
            })
            .collect()
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nla_choice_is_explicit_and_kerberos_needs_fqdn_upn_and_kdc_port() {
        let mode = Nla::KerberosOnly { kdc_port: 1088 };
        let user = "qa@LAB.INVALID";
        let host = "desk.lab.invalid";
        assert!(mode.valid_for(host, user));
        assert!(Nla::SystemKerberosOnly.valid_for(host, user));
        assert!(!Nla::KerberosOnly { kdc_port: 0 }.valid_for(host, user));
        assert!(Nla::Ntlm.valid_for("127.0.0.1", "qa"));
        assert!(Nla::ConfirmNtlm.valid_for("127.0.0.1", "qa"));
        for bad in [
            "127.0.0.1",
            "::1",
            "desk",
            "a..b",
            "a.b:88",
            "a.b/other",
            "-a.b",
            "a-.b",
        ] {
            assert!(!mode.valid_for(bad, user), "host {bad}");
            assert!(!Nla::SystemKerberosOnly.valid_for(bad, user));
        }
        for bad in [
            "",
            "qa",
            "@LAB.INVALID",
            "a@b@lab.invalid",
            "LAB\\qa",
            "a b@LAB.INVALID",
            "qa@LAB",
        ] {
            assert!(!mode.valid_for(host, bad), "user {bad}");
            assert!(!Nla::SystemKerberosOnly.valid_for(host, bad));
        }
        let mut options = Options::default();
        assert_eq!(options.nla, Nla::ConfirmNtlm);
        options.nla = mode;
        options.link = LinkProfile::Lan;
        assert_eq!(options.effective().nla, mode);
        assert!(!options.is_default());
        options.nla = Nla::SystemKerberosOnly;
        assert_eq!(options.effective().nla, Nla::SystemKerberosOnly);
        assert!(!options.is_default());
    }

    #[test]
    fn screen_alias_tracks_the_live_owner_and_expires_with_it() {
        let owner = Arc::new(NlaPackage::Kerberos);
        let screen = Screen::activated(&owner);
        assert_eq!(screen.nla_package(), Some(NlaPackage::Kerberos));
        assert!(!screen.activation_expired());
        let copy = screen.clone();
        drop(owner);
        assert_eq!(screen.nla_package(), None);
        assert_eq!(copy.nla_package(), None);
        assert!(screen.activation_expired());
        assert!(copy.activation_expired());
        assert_eq!(Screen::default().nla_package(), None);
        assert!(!Screen::default().activation_expired());
    }

    #[test]
    fn rdp131_bounded_bursts_match_every_pixel_after_resize_and_full_drain() {
        let screen = Screen::default();
        let (w, h) = (512usize, 256usize);
        let mut source = vec![255; w * h * 4];
        let size = Some((w as u16, h as u16));
        assert!(screen.update(512, 256, &source));
        let mut receiver = screen.take().unwrap().rgba;
        for batch in 1..=42 {
            for k in 0..batch {
                let x = (k * 181 + batch * 71) % w;
                let y = (k * 73 + batch * 89) % h;
                source[(y * w + x) * 4] ^= 127;
                let (x, y) = (x as u16, y as u16);
                assert_eq!(screen.paint(512, 256, &source, [x, y, x, y]), Some(true));
            }
            let changes = screen.take_damage(size);
            assert!(!changes.is_empty() && changes.len() <= 16);
            assert!(changes.iter().map(|d| d.2.rgba.len()).sum::<usize>() <= source.len());
            for (dim, [x, y], f) in changes {
                assert_eq!(Some(dim), size);
                for (row, data) in f.rgba.chunks_exact(usize::from(f.width) * 4).enumerate() {
                    let start = ((row + y) * w + x) * 4;
                    receiver[start..start + data.len()].copy_from_slice(data);
                }
            }
            assert!(receiver.as_ref() == source);
            assert!(screen.take().is_none());
        }
        source[0] = 1;
        source[4 * w * h - 4] = 2;
        for r in [[0, 0, 0, 0], [511, 255, 511, 255]] {
            assert_eq!(screen.paint(512, 256, &source, r), Some(true));
        }
        assert!(screen.take().unwrap().rgba.as_ref() == source);
        assert!(screen.take_damage(size).is_empty());
        screen.paint(256, 512, &source, [0, 0, 0, 0]).unwrap();
        screen.paint(512, 256, &source, [0, 0, 0, 0]).unwrap();
        let changes = screen.take_damage(size);
        assert_eq!(changes.len(), 1);
        assert!(changes[0].2.rgba.as_ref() == source);
    }
    #[test]
    fn burst_merges_tiles_and_resize_forces_full_refresh() {
        let s = Screen::default();
        let mut src = [0; 48];
        let size = Some((4, 3));
        assert_eq!(s.paint(4, 3, &src, [2, 1, 2, 1]), Some(true));
        assert_eq!(s.take_damage(None).pop().unwrap().2.rgba.len(), 48);
        src[20] = 55;
        src[44] = 87;
        for a in [[1, 1, 1, 1], [3, 2, 3, 2]] {
            assert_eq!(s.paint(4, 3, &src, a), Some(true));
        }
        let (_, offset, f) = s.take_damage(size).pop().unwrap();
        assert_eq!(offset, [1, 1]);
        assert_eq!((f.width, f.height), (3, 2));
        assert_eq!((f.rgba[0], f.rgba[20], f.rgba[23]), (55, 87, 255));
        assert!(s.take().is_none());
        src[47] = 18;
        assert_eq!(s.paint(4, 3, &src, [3, 2, 3, 2]), Some(false));
        assert_eq!(s.paint(3, 4, &src, [0, 0, 0, 0]), Some(true));
        assert_eq!(s.take_damage(size).pop().unwrap().2.rgba[44], 87);
    }
    #[test]
    fn p7_display_screen_generation_gap_seam_strip_and_partial_after_reset() {
        use display::{Grid, Plan, Scale};
        let quad = Plan::new(
            Grid::Quad,
            3,
            [Scale::Native, Scale::Medium, Scale::Large, Scale::Double],
        )
        .unwrap()
        .layout();
        let screen = Screen::default();
        let generation = screen.replace_layout(quad).unwrap();
        let width = 2048u16;
        let height = 1536u16;
        let mut source = vec![0u8; usize::from(width) * usize::from(height) * 4];
        for px in source.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        assert!(screen.update(width, height, &source));
        let _ = screen.take_damage(Some((width, height)));
        // A narrow strip crossing the central seam reaches both panels.
        for y in 100..=103 {
            for x in 1022..=1026 {
                let index = (y * usize::from(width) + x) * 4;
                source[index..index + 4].copy_from_slice(&[210, 30, 40, 255]);
            }
        }
        assert_eq!(
            screen.paint(width, height, &source, [1022, 100, 1026, 103]),
            Some(true)
        );
        let damage = screen.take_damage(Some((width, height)));
        assert_eq!(damage.len(), 1);
        assert_eq!(damage[0].1, [1022, 100]);
        assert_eq!((damage[0].2.width, damage[0].2.height), (5, 4));
        assert_eq!(&damage[0].2.rgba[..4], &[210, 30, 40, 255]);
        assert_eq!(&damage[0].2.rgba[8..12], &[210, 30, 40, 255]);
        // Generation + panel + panel-local pixel are all part of the D1 point.
        let left = screen.display_point(1023, 767).unwrap();
        let right = screen.display_point(1024, 768).unwrap();
        assert_eq!(left.generation, generation);
        assert_eq!(left.panel, 1);
        assert_eq!((left.x, left.y), (1023, 767));
        assert_eq!(right.generation, generation);
        assert_eq!(right.panel, 4);
        assert_eq!((right.x, right.y), (0, 0));
        assert_eq!((right.canvas_x, right.canvas_y), (1024, 768));

        // Reactivation at the same dimensions rotates generation and clears old
        // pixels; the next partial strip only paints from the fresh decoder.
        assert_eq!(screen.replace_layout(quad), Some(generation + 1));
        assert!(screen.take().is_none());
        let mut fresh = vec![0u8; usize::from(width) * usize::from(height) * 4];
        for px in fresh.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        for y in 900..=901 {
            for x in 1023..=1024 {
                let index = (y * usize::from(width) + x) * 4;
                fresh[index..index + 4].copy_from_slice(&[9, 180, 70, 255]);
            }
        }
        assert_eq!(
            screen.paint(width, height, &fresh, [1023, 900, 1024, 901]),
            Some(true)
        );
        let frame = screen.take().expect("fresh frame after reactivation");
        let old = (100 * usize::from(width) + 1023) * 4;
        assert_eq!(&frame.rgba[old..old + 4], &[0, 0, 0, 255], "old pixel gone");
        let seam = (900 * usize::from(width) + 1024) * 4;
        assert_eq!(&frame.rgba[seam..seam + 4], &[9, 180, 70, 255]);

        // Removing the upper-left panel leaves an internal hole: points there
        // are refused, clamping lands on a remaining panel, and the generation
        // changes even though the bounding size is identical.
        let removed = quad.remove(1).unwrap();
        let next = screen.replace_layout(removed).unwrap();
        assert!(next > generation + 1);
        assert_eq!(screen.display_point(100, 100), None);
        let clamped = screen.clamp_point(100, 100).unwrap();
        assert!(screen.display_point(clamped.0, clamped.1).is_some());
        let inside = screen.display_point(1500, 1000).unwrap();
        assert_eq!(inside.generation, next);
        assert_eq!(inside.panel, 4);
    }

    #[test]
    fn only_latest_complete_frame_is_retained_and_no_debug_leak() {
        let s = Screen::default();
        assert!(!s.update(2049, 8, &[]));
        assert!(!s.update(1, 1, &[1; 3]));
        assert!(s.update(1, 1, &[1; 4]));
        assert!(s.clone().update(1, 1, &[9; 4]));
        assert_eq!(&*s.take().unwrap().rgba, &[9; 4]);
        assert!(s.take().is_none());
        let e = crate::Event::RdpScreen { pane: 1, screen: s };
        assert_eq!(format!("{e:?}"), "RdpScreen");
        let c = crate::Command::RdpInput {
            pane: 1,
            events: vec![Input::Unicode {
                unit: 88,
                down: true,
            }],
        };
        assert_eq!(format!("{c:?}"), "RdpInput");
    }
}
