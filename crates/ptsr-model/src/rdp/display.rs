//! Virtual panels only. GCC edges are signed and inclusive relative to the
//! primary panel at (0, 0). Bitmap and input coordinates are unsigned pixels
//! relative to the whole bounding box, including gaps between panels.
use super::Resolution;
use serde::{Deserialize, Serialize};

pub const MAX_PANELS: usize = 4;
const MIN_SIDE: u16 = 200;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Grid {
    #[default]
    Across,
    Down,
    HdDown,
    Triple,
    Quad,
}

impl Grid {
    pub const ALL: [Self; 5] = [
        Self::Across,
        Self::Down,
        Self::HdDown,
        Self::Triple,
        Self::Quad,
    ];

    pub fn shape(self) -> (u16, u16, u16, u16) {
        match self {
            Self::Across => (2, 1, 1024, 768),
            Self::Down => (1, 2, 1024, 768),
            Self::HdDown => (1, 2, 1280, 720),
            Self::Triple => (3, 1, 640, 480),
            Self::Quad => (2, 2, 1024, 768),
        }
    }

    pub fn count(self) -> usize {
        let (cols, rows, ..) = self.shape();
        usize::from(cols * rows)
    }

    pub fn size(self) -> (u16, u16) {
        let (cols, rows, w, h) = self.shape();
        (cols * w, rows * h)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Scale {
    #[default]
    Native,
    Medium,
    Large,
    Double,
}

impl Scale {
    pub const ALL: [Self; 4] = [Self::Native, Self::Medium, Self::Large, Self::Double];

    pub fn percent(self) -> u32 {
        match self {
            Self::Native => 100,
            Self::Medium => 125,
            Self::Large => 150,
            Self::Double => 200,
        }
    }

    fn valid(percent: u32) -> bool {
        (100..=500).contains(&percent)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "Settings")]
pub struct Plan {
    grid: Grid,
    primary: u8,
    scales: [Scale; 4],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    grid: Grid,
    primary: u8,
    scales: [Scale; 4],
}

impl TryFrom<Settings> for Plan {
    type Error = &'static str;

    fn try_from(value: Settings) -> Result<Self, Self::Error> {
        Self::new(value.grid, value.primary, value.scales).ok_or("invalid primary monitor")
    }
}

impl Plan {
    pub fn new(grid: Grid, primary: u8, scales: [Scale; 4]) -> Option<Self> {
        (usize::from(primary) < grid.count()).then_some(Self {
            grid,
            primary,
            scales,
        })
    }

    pub fn grid(self) -> Grid {
        self.grid
    }

    pub fn primary(self) -> u8 {
        self.primary
    }

    pub fn scales(self) -> [Scale; 4] {
        self.scales
    }

    pub fn panels(self) -> impl Iterator<Item = Panel> {
        let (cols, _, w, h) = self.grid.shape();
        let origin = move |index: usize| {
            let index = index as u16;
            (i32::from(index % cols * w), i32::from(index / cols * h))
        };
        let primary = usize::from(self.primary);
        let (px, py) = origin(primary);
        (0..self.grid.count()).map(move |index| {
            let (x, y) = origin(index);
            let (left, top) = (x - px, y - py);
            Panel {
                id: index as u8 + 1,
                left,
                top,
                right: left + i32::from(w) - 1,
                bottom: top + i32::from(h) - 1,
                primary: index == primary,
                scale: self.scales[index].percent(),
            }
        })
    }

    pub fn layout(self) -> Layout {
        Layout::from_plan(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Panel {
    pub id: u8,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub primary: bool,
    pub scale: u32,
}

impl Panel {
    pub fn width(self) -> u16 {
        (self.right - self.left + 1).max(0) as u16
    }

    pub fn height(self) -> u16 {
        (self.bottom - self.top + 1).max(0) as u16
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PanelPoint {
    /// Stable panel identity from the confirmed layout.
    pub panel: u8,
    /// Pixel within this panel (not the whole canvas).
    pub x: u16,
    pub y: u16,
    /// Pixel in the whole canvas, for the wire coordinate contract.
    pub canvas_x: u16,
    pub canvas_y: u16,
}

/// Result of mapping a display point through the confirmed layout generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayPoint {
    pub generation: u64,
    pub panel: u8,
    pub x: u16,
    pub y: u16,
    pub canvas_x: u16,
    pub canvas_y: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutError {
    Empty,
    TooMany,
    BadPanel,
    DuplicateId,
    PrimaryCount,
    PrimaryOrigin,
    BadSize,
    OddWidth,
    TooSmall,
    TooLarge,
    BadScale,
    Overlap,
    NotAdjacent,
    MissingPanel,
    BadOrder,
    NotConfirmed,
    Frame,
}

impl std::fmt::Display for LayoutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for LayoutError {}

impl LayoutError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Empty => "layout has no panels",
            Self::TooMany => "layout has too many panels",
            Self::BadPanel => "panel rectangle is invalid",
            Self::DuplicateId => "panel identifiers must be unique",
            Self::PrimaryCount => "layout needs exactly one primary panel",
            Self::PrimaryOrigin => "primary panel must start at (0, 0)",
            Self::BadSize => "panel size is outside the client frame limits",
            Self::OddWidth => "panel width must be even",
            Self::TooSmall => "panel is smaller than the protocol minimum",
            Self::TooLarge => "panel is larger than the client frame limit",
            Self::BadScale => "DPI scale is outside 100..=500 percent",
            Self::Overlap => "panels must not overlap",
            Self::NotAdjacent => "panels must form one connected layout",
            Self::MissingPanel => "panel not found",
            Self::BadOrder => "panel order is not a permutation of identifiers",
            Self::NotConfirmed => "server did not confirm the requested layout",
            Self::Frame => "layout bounding box exceeds the client frame limits",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Layout {
    panels: [Panel; MAX_PANELS],
    count: u8,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LayoutWire {
    panels: Vec<Panel>,
}

impl Serialize for Layout {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        LayoutWire {
            panels: self.panels().to_vec(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Layout {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = LayoutWire::deserialize(deserializer)?;
        Self::new(&wire.panels).map_err(serde::de::Error::custom)
    }
}

impl Default for Layout {
    fn default() -> Self {
        Layout::single(1024, 768)
    }
}

impl Layout {
    pub fn new(panels: &[Panel]) -> Result<Self, LayoutError> {
        if panels.is_empty() {
            return Err(LayoutError::Empty);
        }
        if panels.len() > MAX_PANELS {
            return Err(LayoutError::TooMany);
        }
        let mut array = [Panel {
            id: 1,
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
            primary: true,
            scale: 100,
        }; MAX_PANELS];
        for (slot, panel) in array.iter_mut().zip(panels) {
            *slot = *panel;
        }
        let layout = Self {
            panels: array,
            count: panels.len() as u8,
        };
        layout.validate()?;
        Ok(layout)
    }

    pub fn from_plan(plan: Plan) -> Self {
        let panels: Vec<_> = plan.panels().collect();
        Self::new(&panels).expect("preset plans are valid layouts")
    }

    pub fn single(width: u16, height: u16) -> Self {
        let width = width.max(1);
        let height = height.max(1);
        let mut panels = [Panel {
            id: 1,
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
            primary: true,
            scale: 100,
        }; MAX_PANELS];
        panels[0] = Panel {
            id: 1,
            left: 0,
            top: 0,
            right: i32::from(width) - 1,
            bottom: i32::from(height) - 1,
            primary: true,
            scale: 100,
        };
        Self { panels, count: 1 }
    }

    pub fn panels(&self) -> &[Panel] {
        &self.panels[..usize::from(self.count)]
    }

    pub fn len(&self) -> usize {
        usize::from(self.count)
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn primary(&self) -> Option<Panel> {
        self.panels().iter().copied().find(|p| p.primary)
    }

    pub fn bounds(&self) -> (i32, i32, i32, i32) {
        let panels = self.panels();
        let left = panels.iter().map(|p| p.left).min().unwrap_or(0);
        let top = panels.iter().map(|p| p.top).min().unwrap_or(0);
        let right = panels.iter().map(|p| p.right).max().unwrap_or(0);
        let bottom = panels.iter().map(|p| p.bottom).max().unwrap_or(0);
        (left, top, right, bottom)
    }

    /// Bounding canvas size in pixels, including internal gaps.
    pub fn size(&self) -> (u16, u16) {
        let (left, top, right, bottom) = self.bounds();
        (
            (right - left + 1).max(0) as u16,
            (bottom - top + 1).max(0) as u16,
        )
    }

    pub fn area(&self) -> u64 {
        self.panels()
            .iter()
            .map(|p| u64::from(p.width()) * u64::from(p.height()))
            .sum()
    }

    pub fn validate(&self) -> Result<(), LayoutError> {
        let panels = self.panels();
        if panels.is_empty() {
            return Err(LayoutError::Empty);
        }
        let mut ids = 0u32;
        let mut primaries = 0;
        for (index, panel) in panels.iter().enumerate() {
            if panel.id == 0 || panel.id > MAX_PANELS as u8 {
                return Err(LayoutError::BadPanel);
            }
            let bit = 1u32 << (panel.id - 1);
            if ids & bit != 0 {
                return Err(LayoutError::DuplicateId);
            }
            ids |= bit;
            if panel.primary {
                primaries += 1;
                if panel.left != 0 || panel.top != 0 {
                    return Err(LayoutError::PrimaryOrigin);
                }
            }
            if panel.right < panel.left || panel.bottom < panel.top {
                return Err(LayoutError::BadPanel);
            }
            if panel.right.abs_diff(panel.left) >= 2048 || panel.bottom.abs_diff(panel.top) >= 1536
            {
                return Err(LayoutError::TooLarge);
            }
            let width = panel.width();
            let height = panel.height();
            if width == 0 || height == 0 {
                return Err(LayoutError::BadPanel);
            }
            if !width.is_multiple_of(2) {
                return Err(LayoutError::OddWidth);
            }
            if width < MIN_SIDE || height < MIN_SIDE {
                return Err(LayoutError::TooSmall);
            }
            if !Scale::valid(panel.scale) {
                return Err(LayoutError::BadScale);
            }
            for other in &panels[..index] {
                if panel.left <= other.right
                    && other.left <= panel.right
                    && panel.top <= other.bottom
                    && other.top <= panel.bottom
                {
                    return Err(LayoutError::Overlap);
                }
            }
        }
        if primaries != 1 {
            return Err(LayoutError::PrimaryCount);
        }
        let mut reached = 1u32;
        loop {
            let before = reached;
            for (index, a) in panels.iter().enumerate() {
                if reached & (1 << index) == 0 {
                    continue;
                }
                for (j, b) in panels.iter().enumerate() {
                    if a.left <= b.right.saturating_add(1)
                        && b.left <= a.right.saturating_add(1)
                        && a.top <= b.bottom.saturating_add(1)
                        && b.top <= a.bottom.saturating_add(1)
                    {
                        reached |= 1 << j;
                    }
                }
            }
            if reached.count_ones() as usize == panels.len() {
                break;
            }
            if reached == before {
                return Err(LayoutError::NotAdjacent);
            }
        }
        let (w, h) = self.size();
        if !super::Frame::valid_size(w, h) {
            return Err(LayoutError::Frame);
        }
        Ok(())
    }

    fn panel_canvas(&self, panel: Panel) -> (i32, i32, i32, i32) {
        let (min_left, min_top, ..) = self.bounds();
        (
            panel.left - min_left,
            panel.top - min_top,
            panel.right - min_left,
            panel.bottom - min_top,
        )
    }

    /// Locate a canvas pixel in a confirmed panel. Holes return None.
    pub fn at(&self, canvas_x: u16, canvas_y: u16) -> Option<PanelPoint> {
        let (min_left, min_top, right, bottom) = self.bounds();
        let x = i32::from(canvas_x) + min_left;
        let y = i32::from(canvas_y) + min_top;
        if x > right || y > bottom {
            return None;
        }
        let panel = self
            .panels()
            .iter()
            .copied()
            .find(|p| (p.left..=p.right).contains(&x) && (p.top..=p.bottom).contains(&y))?;
        Some(PanelPoint {
            panel: panel.id,
            x: (x - panel.left) as u16,
            y: (y - panel.top) as u16,
            canvas_x,
            canvas_y,
        })
    }

    /// Clamp a canvas point into the nearest confirmed panel, for button release.
    pub fn clamp_to_panel(&self, canvas_x: u16, canvas_y: u16) -> Option<PanelPoint> {
        if let Some(point) = self.at(canvas_x, canvas_y) {
            return Some(point);
        }
        let (min_left, min_top, ..) = self.bounds();
        let x = i32::from(canvas_x) + min_left;
        let y = i32::from(canvas_y) + min_top;
        let mut best: Option<(i64, PanelPoint)> = None;
        for panel in self.panels().iter().copied() {
            let cx = x.clamp(panel.left, panel.right);
            let cy = y.clamp(panel.top, panel.bottom);
            let dx = i64::from(cx - x);
            let dy = i64::from(cy - y);
            let distance = dx * dx + dy * dy;
            let point = PanelPoint {
                panel: panel.id,
                x: (cx - panel.left) as u16,
                y: (cy - panel.top) as u16,
                canvas_x: (cx - min_left) as u16,
                canvas_y: (cy - min_top) as u16,
            };
            if best.is_none_or(|(best_distance, _)| distance < best_distance) {
                best = Some((distance, point));
            }
        }
        best.map(|(_, point)| point)
    }

    pub fn with_scale(mut self, id: u8, scale: Scale) -> Result<Self, LayoutError> {
        let panel = self.panels[..usize::from(self.count)]
            .iter_mut()
            .find(|panel| panel.id == id)
            .ok_or(LayoutError::MissingPanel)?;
        panel.scale = scale.percent();
        Ok(self)
    }

    pub fn with_primary(&self, id: u8) -> Result<Self, LayoutError> {
        let Some(panel) = self.panels().iter().copied().find(|p| p.id == id) else {
            return Err(LayoutError::MissingPanel);
        };
        let (dx, dy) = (panel.left, panel.top);
        let mut panels: Vec<_> = self
            .panels()
            .iter()
            .copied()
            .map(|mut p| {
                p.left -= dx;
                p.top -= dy;
                p.right -= dx;
                p.bottom -= dy;
                p.primary = p.id == id;
                p
            })
            .collect();
        panels.sort_by_key(|p| p.id);
        Self::new(&panels)
    }

    /// Remove one identifiable panel while keeping the remaining rectangles in
    /// place. If the primary is removed, the first remaining panel becomes the
    /// primary and all coordinates are translated to keep its old rectangle.
    pub fn remove(&self, id: u8) -> Result<Self, LayoutError> {
        let mut panels: Vec<_> = self
            .panels()
            .iter()
            .copied()
            .filter(|p| p.id != id)
            .collect();
        if panels.len() == self.panels().len() {
            return Err(LayoutError::MissingPanel);
        }
        if !panels.iter().any(|p| p.primary) {
            let Some(primary) = panels.first().copied() else {
                return Err(LayoutError::Empty);
            };
            let (dx, dy) = (primary.left, primary.top);
            for panel in &mut panels {
                panel.left -= dx;
                panel.top -= dy;
                panel.right -= dx;
                panel.bottom -= dy;
                if panel.id == primary.id {
                    panel.primary = true;
                }
            }
        }
        Self::new(&panels)
    }

    /// Identity of the visually upper-left panel.
    pub fn top_left(&self) -> Option<u8> {
        self.panels()
            .iter()
            .min_by_key(|p| (p.top, p.left, p.id))
            .map(|p| p.id)
    }

    /// Reassign identities and their DPI scales to the same physical
    /// rectangles, in the order supplied by `order`.
    pub fn permute(&self, order: &[u8]) -> Result<Self, LayoutError> {
        if order.len() != self.len() {
            return Err(LayoutError::BadOrder);
        }
        let mut seen = 0u32;
        for id in order {
            if *id == 0 || *id > MAX_PANELS as u8 {
                return Err(LayoutError::BadOrder);
            }
            let bit = 1u32 << (*id - 1);
            if seen & bit != 0 || !self.panels().iter().any(|p| p.id == *id) {
                return Err(LayoutError::BadOrder);
            }
            seen |= bit;
        }
        let panels: Vec<_> = self
            .panels()
            .iter()
            .zip(order)
            .map(|(slot, &id)| {
                let identity = self
                    .panels()
                    .iter()
                    .copied()
                    .find(|p| p.id == id)
                    .expect("validated permutation");
                Panel {
                    id,
                    left: slot.left,
                    top: slot.top,
                    right: slot.right,
                    bottom: slot.bottom,
                    primary: slot.primary,
                    scale: identity.scale,
                }
            })
            .collect();
        Self::new(&panels)
    }

    pub fn swap_identities(&self, first: u8, second: u8) -> Result<Self, LayoutError> {
        if first == second {
            return Ok(*self);
        }
        if !self.panels().iter().any(|p| p.id == first)
            || !self.panels().iter().any(|p| p.id == second)
        {
            return Err(LayoutError::MissingPanel);
        }
        let mut order: Vec<u8> = self.panels().iter().map(|p| p.id).collect();
        let indexes = |id| self.panels().iter().position(|p| p.id == id).unwrap();
        order.swap(indexes(first), indexes(second));
        self.permute(&order)
    }

    /// Scale this topology into a new bounding box. A target that would need
    /// overlapping/gapped or sub-minimum panels is refused instead of guessed.
    pub fn resize_to(&self, width: u16, height: u16) -> Result<Self, LayoutError> {
        if !super::Frame::valid_size(width, height) {
            return Err(LayoutError::Frame);
        }
        if !width.is_multiple_of(2) {
            return Err(LayoutError::OddWidth);
        }
        let (old_w, old_h) = self.size();
        if old_w == 0 || old_h == 0 {
            return Err(LayoutError::BadSize);
        }
        let (min_left, min_top, ..) = self.bounds();
        let primary = self.primary().ok_or(LayoutError::PrimaryCount)?;
        let primary_canvas_left = primary.left - min_left;
        let primary_canvas_top = primary.top - min_top;
        let edge_x = |x: i32| -> i32 {
            // Only widths must be even. A height-only resize must not move
            // staggered panels whose canvas offsets are odd.
            if width == old_w {
                return x;
            }
            // Canvas coordinates already include the translation. Round a
            // shared edge once in two-pixel units, not each panel's width.
            let numerator = i64::from(x) * i64::from(width / 2);
            2 * ((numerator + i64::from(old_w) / 2) / i64::from(old_w)) as i32
        };
        let edge_y = |y: i32| -> i32 {
            let numerator = i64::from(y) * i64::from(height);
            ((numerator + i64::from(old_h) / 2) / i64::from(old_h)) as i32
        };
        let new_primary_left = edge_x(primary_canvas_left);
        let new_primary_top = edge_y(primary_canvas_top);
        let mut panels = Vec::with_capacity(self.len());
        for panel in self.panels().iter().copied() {
            let (x0, y0, _, _) = self.panel_canvas(panel);
            let (x0, y0, x1, y1) = (
                x0,
                y0,
                x0 + i32::from(panel.width()),
                y0 + i32::from(panel.height()),
            );
            let left = edge_x(x0) - new_primary_left;
            let top = edge_y(y0) - new_primary_top;
            let right = edge_x(x1) - new_primary_left - 1;
            let bottom = edge_y(y1) - new_primary_top - 1;
            if right < left || bottom < top {
                return Err(LayoutError::TooSmall);
            }
            let width_n = (right - left + 1) as u16;
            let height_n = (bottom - top + 1) as u16;
            if !width_n.is_multiple_of(2) {
                return Err(LayoutError::OddWidth);
            }
            if width_n < MIN_SIDE || height_n < MIN_SIDE {
                return Err(LayoutError::TooSmall);
            }
            panels.push(Panel {
                id: panel.id,
                left,
                top,
                right,
                bottom,
                primary: panel.primary,
                scale: panel.scale,
            });
        }
        let resized = Self::new(&panels)?;
        if resized.size() != (width, height) {
            return Err(LayoutError::BadSize);
        }
        Ok(resized)
    }
}

impl Resolution {
    pub fn single(self) -> Self {
        match self {
            Self::Displays(selection) => match selection.single {
                Single::Standard => Self::Standard,
                Single::Hd => Self::Hd,
                Single::Sxga => Self::Sxga,
                Single::HdPlus => Self::HdPlus,
                Single::FullHd => Self::FullHd,
            },
            single => single,
        }
    }

    /// Change the fallback resolution without resetting a custom topology.
    pub fn with_single(self, fallback: Self) -> Self {
        let mut result = fallback.with_plan(self.plan());
        if let (Self::Displays(old), Self::Displays(new)) = (self, &mut result) {
            new.layout = old.layout;
        }
        result
    }

    pub fn with_plan(self, plan: Plan) -> Self {
        let single = match self {
            Self::Standard => Single::Standard,
            Self::Hd => Single::Hd,
            Self::Sxga => Single::Sxga,
            Self::HdPlus => Single::HdPlus,
            Self::FullHd => Single::FullHd,
            Self::Displays(selection) => selection.single,
        };
        Self::Displays(Selection {
            single,
            plan,
            layout: None,
        })
    }

    /// Store an explicit custom topology (removed panel, permuted identities).
    pub fn with_layout(self, layout: Layout) -> Self {
        let single = match self {
            Self::Standard => Single::Standard,
            Self::Hd => Single::Hd,
            Self::Sxga => Single::Sxga,
            Self::HdPlus => Single::HdPlus,
            Self::FullHd => Single::FullHd,
            Self::Displays(selection) => selection.single,
        };
        Self::Displays(Selection {
            single,
            plan: self.plan(),
            layout: Some(layout),
        })
    }

    pub fn plan(self) -> Plan {
        match self {
            Self::Displays(selection) => selection.plan,
            _ => Plan::default(),
        }
    }

    /// Requested topology for this selection. A single preset keeps the legacy
    /// horizontal-pair plan (default Across) when multiple monitors are
    /// requested; a real single-display session uses [`Layout::single`].
    pub fn layout(self) -> Layout {
        match self {
            Self::Displays(selection) => selection
                .layout
                .unwrap_or_else(|| Layout::from_plan(selection.plan)),
            single => Layout::from_plan(single.plan()),
        }
    }
}

// A non-recursive fallback: profiles cannot nest display selections.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
enum Single {
    Standard,
    Hd,
    Sxga,
    HdPlus,
    FullHd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    single: Single,
    plan: Plan,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    layout: Option<Layout>,
}

#[test]
fn d4_display_fallback_preserves_custom_panel_settings() {
    let plan = Plan::new(Grid::Quad, 3, Scale::ALL).unwrap();
    let layout = plan.layout().remove(1).unwrap().with_primary(2).unwrap();
    let edited = layout.with_scale(3, Scale::Double).unwrap();
    let selection = Resolution::FullHd.with_plan(plan).with_layout(edited);
    let changed = selection.with_single(Resolution::Hd);
    assert_eq!(changed.single(), Resolution::Hd);
    assert_eq!(changed.layout(), edited);
    assert_eq!(changed.layout().at(50, 50), None);
    assert_eq!(changed.layout().primary().unwrap().scale, 125);
}

#[test]
fn d4_display_disconnected_pairs() {
    let layout = Plan::new(Grid::Quad, 0, Scale::ALL).unwrap().layout();
    let mut panels = layout.panels().to_vec();
    for (panel, left) in panels.iter_mut().zip([0, 200, 800, 1000]) {
        panel.left = left;
        panel.right = left + 199;
        panel.top = 0;
        panel.bottom = 199;
    }
    assert_eq!(Layout::new(&panels), Err(LayoutError::NotAdjacent));
    let scaled = layout
        .with_primary(4)
        .unwrap()
        .resize_to(1282, 801)
        .unwrap();
    assert_eq!(scaled.size(), (1282, 801));
    assert_eq!(scaled.at(641, 400).unwrap().panel, 1);
    assert_eq!(scaled.at(642, 401).unwrap().panel, 4);
}

#[test]
fn p7_display_all_grids_tile_without_gaps_for_each_primary() {
    use super::Frame;
    for grid in Grid::ALL {
        let (w, h) = grid.size();
        assert!(Frame::valid_size(w, h));
        assert!(Plan::new(grid, grid.count() as u8, Scale::ALL).is_none());
        for primary in 0..grid.count() {
            let plan = Plan::new(grid, primary as u8, Scale::ALL).unwrap();
            let panels: Vec<_> = plan.panels().collect();
            assert_eq!(panels.iter().filter(|p| p.primary).count(), 1);
            let main = &panels[primary];
            assert!(main.primary && main.left == 0 && main.top == 0);
            let mut area = 0;
            for (i, p) in panels.iter().enumerate() {
                assert!(p.left >= panels[0].left && p.top >= panels[0].top);
                assert!(p.right - panels[0].left < i32::from(w));
                assert!(p.bottom - panels[0].top < i32::from(h));
                area += (p.right - p.left + 1) * (p.bottom - p.top + 1);
                for other in &panels[..i] {
                    assert!(other.right < p.left || other.bottom < p.top);
                }
            }
            assert_eq!(area, i32::from(w) * i32::from(h));
            for single in Resolution::ALL {
                assert_eq!(single.with_plan(plan).single(), single);
            }
        }
    }
}

#[test]
fn p7_display_layout_supports_removed_panel_permutation_and_gaps() {
    let quad = Plan::new(
        Grid::Quad,
        3,
        [Scale::Native, Scale::Medium, Scale::Large, Scale::Double],
    )
    .unwrap()
    .layout();
    assert_eq!(quad.size(), (2048, 1536));
    assert_eq!(quad.len(), 4);
    // Removing the upper-left panel keeps the other three on their pixels;
    // the upper-left quadrant becomes an internal hole.
    let before_top_left = quad.top_left().unwrap();
    let removed = quad.remove(1).unwrap();
    assert_eq!(removed.len(), 3);
    assert_eq!(removed.size(), (2048, 1536));
    let top_left = removed.top_left().unwrap();
    assert_ne!(removed.top_left(), Some(before_top_left));
    assert_eq!(removed.at(100, 100), None, "hole must not map to a panel");
    assert!(removed.at(100, 1000).is_some());
    assert!(removed.at(1500, 100).is_some());
    assert!(removed.at(1500, 1000).is_some());
    assert_ne!(top_left, before_top_left);
    // Permuting identities with the same rectangles changes the mapping but
    // not the canvas size or physical geometry.
    let swapped = quad.swap_identities(1, 2).unwrap();
    assert_eq!(swapped.size(), quad.size());
    assert_eq!(
        swapped.panels().iter().map(|p| p.left).collect::<Vec<_>>(),
        quad.panels().iter().map(|p| p.left).collect::<Vec<_>>()
    );
    assert_ne!(swapped.at(10, 10), quad.at(10, 10));
    let ordered = quad.permute(&[4, 3, 2, 1]).unwrap();
    assert_eq!(ordered.len(), 4);
    assert_eq!(ordered.size(), quad.size());
    // Scaling to a new viewport keeps adjacency and exact bounds.
    let resized = quad.resize_to(1280, 800).unwrap();
    assert_eq!(resized.size(), (1280, 800));
    assert_eq!(resized.len(), 4);
    assert_eq!(resized.primary().unwrap().width(), 640);
    assert_eq!(resized.primary().unwrap().height(), 400);
    // Invalid layouts are refused rather than silently repaired.
    assert_eq!(removed.remove(2).unwrap().len(), 2);
    assert_eq!(
        Layout::new(&[Panel {
            id: 1,
            left: 0,
            top: 0,
            right: 100,
            bottom: 100,
            primary: true,
            scale: 100,
        }]),
        Err(LayoutError::OddWidth)
    );
    assert_eq!(quad.remove(9).unwrap_err(), LayoutError::MissingPanel);
}

#[test]
fn p7_display_custom_layout_selection_preserves_single_and_layout() {
    let quad = Plan::new(Grid::Quad, 3, Scale::ALL).unwrap().layout();
    let custom = quad.remove(1).unwrap().swap_identities(2, 3).unwrap();
    let selected = Resolution::FullHd.with_layout(custom);
    assert_eq!(selected.layout(), custom);
    assert_eq!(selected.single(), Resolution::FullHd);
    let replaced = selected.with_plan(Plan::default());
    assert_eq!(replaced.layout(), Layout::from_plan(Plan::default()));
}
