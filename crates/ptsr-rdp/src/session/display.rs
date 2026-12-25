use super::Failure;
use ironrdp_connector::{Config, DesktopSize};
use ironrdp_displaycontrol::pdu::{
    DeviceScaleFactor, DisplayControlCapabilities, DisplayControlMonitorLayout, MonitorLayoutEntry,
    MonitorOrientation,
};
use ironrdp_pdu::gcc::{
    ClientMonitorData, ClientMonitorExtendedData, ExtendedMonitorInfo, Monitor, MonitorFlags,
    MonitorOrientation as GccOrientation,
};
use ironrdp_pdu::rdp::finalization_messages::MonitorLayoutPdu;
use ptsr_model::rdp::display::{Layout, LayoutError};
use ptsr_model::rdp::{Frame, LayoutSelection, Screen};

/// Outcome of asking the live session to send a complete monitor topology.
/// Confirmation is separate: only a completed reactivation produces it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutRequest {
    Waiting,
    Refused(LayoutError),
    DeliveryError,
}

/// What actually happened at the server's activation boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayEvent {
    Alternative {
        layout: Layout,
    },
    Confirmed {
        layout: Layout,
        generation: u64,
    },
    Refused {
        requested: Layout,
        reason: LayoutError,
    },
}

/// Only `layout` is sent or rendered. `basis` retains the original proportions
/// across successive confirmed resizes, including non-uniform custom layouts.
#[derive(Clone, Copy)]
pub(super) struct Projection {
    pub(super) layout: Layout,
    basis: Layout,
}

pub(super) struct Topology {
    pub(super) confirmed: Projection,
    pub(super) pending: Option<Projection>,
}

impl Topology {
    pub(super) fn new(layout: Layout) -> Self {
        Self {
            confirmed: Projection {
                layout,
                basis: layout,
            },
            pending: None,
        }
    }

    pub(super) fn select(&self, selection: LayoutSelection) -> Result<Projection, LayoutError> {
        // A resize can finish between the menu click and this write. Edit both
        // the confirmed pixels and the unrounded basis, never the stale preview.
        let (current, basis) = match selection.edit {
            Some(edit) => (
                edit.apply(self.confirmed.layout)?,
                edit.apply(self.confirmed.basis)?,
            ),
            None => (selection.basis, selection.basis),
        };
        let layout = selection
            .viewport
            .and_then(|(w, h)| basis.resize_to(w, h).ok())
            .unwrap_or(current);
        Ok(Projection { layout, basis })
    }

    pub(super) fn resize(&self, width: u16, height: u16) -> Result<Projection, super::ResizeError> {
        let basis = self.confirmed.basis;
        let layout = super::resize_target(basis, width, height)?;
        Ok(Projection { layout, basis })
    }

    pub(super) fn finish(
        &mut self,
        size: (u16, u16),
        reply: Option<&MonitorLayoutPdu>,
        screen: &Screen,
    ) -> Result<DisplayEvent, Failure> {
        let mut pending = self.pending.map(|p| p.layout);
        let event = finish_reactivation(
            &mut self.confirmed.layout,
            &mut pending,
            size,
            reply,
            screen,
        )?;
        match (event, self.pending.take()) {
            (DisplayEvent::Confirmed { .. }, Some(sent)) => self.confirmed.basis = sent.basis,
            (DisplayEvent::Alternative { layout }, _) => self.confirmed.basis = layout,
            _ => {} // Refusal or unsolicited confirmation of the current layout.
        }
        Ok(event)
    }
}

pub(super) fn supported(confirm: &[u8]) -> bool {
    use ironrdp_pdu::nego::{ConnectionConfirm, ResponseFlags};
    use ironrdp_pdu::x224::X224;
    matches!(
        ironrdp_core::decode::<X224<ConnectionConfirm>>(confirm),
        Ok(X224(ConnectionConfirm::Response { flags, .. }))
            if flags.contains(ResponseFlags::EXTENDED_CLIENT_DATA_SUPPORTED)
    )
}

fn monitors(layout: Layout) -> Vec<Monitor> {
    layout
        .panels()
        .iter()
        .map(|p| Monitor {
            left: p.left,
            top: p.top,
            right: p.right,
            bottom: p.bottom,
            flags: if p.primary {
                MonitorFlags::PRIMARY
            } else {
                MonitorFlags::empty()
            },
        })
        .collect()
}

pub(super) fn configure(config: &mut Config, layout: Layout) {
    let (width, height) = layout.size();
    config.desktop_size = DesktopSize { width, height };
    let (geometry, scales) = monitor_blocks(layout);
    config.monitor_layout = Some(geometry);
    config.monitor_extended_layout = Some(scales);
    let primary = layout.primary().map_or(100, |p| p.scale);
    config.desktop_scale_factor = primary;
    config.device_scale_factor = Some(100);
    config.desktop_orientation = Some(GccOrientation::Landscape);
}

fn monitor_blocks(layout: Layout) -> (ClientMonitorData, ClientMonitorExtendedData) {
    let geometry = ClientMonitorData {
        monitors: monitors(layout),
    };
    let scales = ClientMonitorExtendedData {
        extended_monitors_info: layout
            .panels()
            .iter()
            .map(|p| ExtendedMonitorInfo {
                // Synthetic displays: no physical host dimensions are disclosed.
                physical_width: 0,
                physical_height: 0,
                orientation: GccOrientation::Landscape,
                desktop_scale_factor: p.scale,
                device_scale_factor: 100,
            })
            .collect(),
    };
    (geometry, scales)
}

#[cfg(test)]
pub(super) fn accept(
    plan: Option<ptsr_model::rdp::display::Plan>,
    size: (u16, u16),
    reply: Option<&MonitorLayoutPdu>,
) -> Result<(), Failure> {
    match plan {
        Some(plan) => accept_layout(Layout::from_plan(plan), size, reply),
        None => accept_layout(Layout::single(size.0, size.1), size, reply),
    }
}

/// Validate that the server confirmed the exact requested topology, not just a
/// bounding size. Server monitor order may differ; duplicates/extra primaries
/// still fail because the count is exact and every expected rectangle is checked.
pub(super) fn accept_layout(
    layout: Layout,
    size: (u16, u16),
    reply: Option<&MonitorLayoutPdu>,
) -> Result<(), Failure> {
    if !Frame::valid_size(size.0, size.1) {
        return Err(Failure::Graphics);
    }
    if size != layout.size() {
        return Err(Failure::Display);
    }
    if layout.len() == 1 && reply.is_none() {
        return Ok(());
    }
    let actual = &reply.ok_or(Failure::Display)?.monitors;
    let expected = monitors(layout);
    if actual.len() != expected.len() || !expected.iter().all(|m| actual.contains(m)) {
        return Err(Failure::Display);
    }
    Ok(())
}

/// Check every requirement before a layout reaches Display Control. In
/// particular, never let `fit_to_capabilities` silently drop monitors or
/// shrink a multi-monitor topology into one rectangle.
pub(super) fn validate_request(
    layout: Layout,
    capabilities: &DisplayControlCapabilities,
) -> Result<(), LayoutError> {
    layout.validate()?;
    let max_monitors = capabilities.max_num_monitors();
    if max_monitors == 0 || layout.len() as u64 > u64::from(max_monitors) {
        return Err(LayoutError::TooMany);
    }
    if layout.area() > capabilities.max_monitor_area() {
        return Err(LayoutError::TooLarge);
    }
    Ok(())
}

/// Build the real Display Control monitor layout PDU body. Every entry keeps
/// its signed offset, even width, DPI scale and primary flag.
pub(super) fn pdu_layout(layout: Layout) -> Result<DisplayControlMonitorLayout, LayoutError> {
    layout.validate()?;
    let mut entries = Vec::with_capacity(layout.len());
    for panel in layout.panels().iter().copied() {
        let width = u32::from(panel.width());
        let height = u32::from(panel.height());
        let entry = if panel.primary {
            MonitorLayoutEntry::new_primary(width, height)
        } else {
            MonitorLayoutEntry::new_secondary(width, height)
        }
        .map_err(|_| LayoutError::BadPanel)?;
        let entry = entry
            .with_orientation(MonitorOrientation::Landscape)
            .with_position(panel.left, panel.top)
            .map_err(|_| LayoutError::PrimaryOrigin)?
            .with_desktop_scale_factor(panel.scale)
            .map_err(|_| LayoutError::BadScale)?;
        let entry = entry
            .with_device_scale_factor(DeviceScaleFactor::from_desktop_scale_factor(panel.scale));
        entries.push(entry);
    }
    DisplayControlMonitorLayout::new(&entries).map_err(|_| LayoutError::Overlap)
}

/// Encode the exact PDU the session sends over the Display Control channel.
#[cfg(test)]
pub(super) fn encode_pdu(layout: Layout) -> Result<Vec<u8>, LayoutError> {
    use ironrdp_core::encode_vec;
    use ironrdp_displaycontrol::pdu::DisplayControlPdu;
    let layout = pdu_layout(layout)?;
    encode_vec(&DisplayControlPdu::from(layout)).map_err(|_| LayoutError::BadPanel)
}

// Finalization does not carry client IDs or DPI. For a different geometry
// assign deterministic local IDs in visual order and use neutral scales.
fn alternative(size: (u16, u16), reply: Option<&MonitorLayoutPdu>) -> Result<Layout, Failure> {
    use ptsr_model::rdp::display::{MAX_PANELS, Panel};
    let Some(reply) = reply else {
        let single = Layout::single(size.0, size.1);
        single.validate().map_err(|_| Failure::Display)?;
        accept_layout(single, size, None)?;
        return Ok(single);
    };
    if reply.monitors.len() > MAX_PANELS {
        return Err(Failure::Display);
    }
    let mut panels: Vec<_> = reply
        .monitors
        .iter()
        .map(|m| Panel {
            id: 0,
            left: m.left,
            top: m.top,
            right: m.right,
            bottom: m.bottom,
            primary: m.flags.contains(MonitorFlags::PRIMARY),
            scale: 100,
        })
        .collect();
    panels.sort_by_key(|p| (p.top, p.left));
    for (index, panel) in panels.iter_mut().enumerate() {
        panel.id = index as u8 + 1;
    }
    let layout = Layout::new(&panels).map_err(|_| Failure::Display)?;
    accept_layout(layout, size, Some(reply))?;
    Ok(layout)
}

/// Apply a completed Deactivation-Reactivation Sequence. Any reactivation
/// rotates the Screen generation and discards old pixels even at the same size.
/// A pending request is confirmed only if the server finalized its exact
/// topology; if the server finalized the previous topology, the request is
/// refused and the previous layout stays authoritative.
pub(super) fn finish_reactivation(
    current: &mut Layout,
    pending: &mut Option<Layout>,
    size: (u16, u16),
    reply: Option<&MonitorLayoutPdu>,
    screen: &Screen,
) -> Result<DisplayEvent, Failure> {
    let requested = *pending;
    let exact = requested.unwrap_or(*current);
    let layout = if accept_layout(exact, size, reply).is_ok() {
        exact
    } else if accept_layout(*current, size, reply).is_ok() {
        *current
    } else {
        alternative(size, reply)?
    };
    let generation = screen.replace_layout(layout).ok_or(Failure::Graphics)?;
    let previous = std::mem::replace(current, layout);
    *pending = None;
    if layout == exact {
        Ok(DisplayEvent::Confirmed { layout, generation })
    } else if layout == previous {
        Ok(DisplayEvent::Refused {
            requested: exact,
            reason: LayoutError::NotConfirmed,
        })
    } else {
        Ok(DisplayEvent::Alternative { layout })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironrdp_displaycontrol::pdu::DisplayControlPdu;
    use ptsr_model::rdp::display::Plan;
    use ptsr_model::rdp::display::{Grid, Panel, Scale};

    fn reply(layout: Layout) -> MonitorLayoutPdu {
        let mut words = vec![layout.len() as i32];
        for panel in layout.panels() {
            words.extend([
                panel.left,
                panel.top,
                panel.right,
                panel.bottom,
                i32::from(panel.primary),
            ]);
        }
        let bytes: Vec<u8> = words.into_iter().flat_map(i32::to_le_bytes).collect();
        ironrdp_core::decode::<MonitorLayoutPdu>(&bytes).unwrap()
    }

    fn quad() -> Layout {
        Layout::from_plan(
            Plan::new(
                Grid::Quad,
                3,
                [Scale::Native, Scale::Medium, Scale::Large, Scale::Double],
            )
            .unwrap(),
        )
    }

    fn paint_marker(screen: &Screen, width: u16, height: u16, x: u16, y: u16, rgba: [u8; 4]) {
        let mut data = vec![7u8; usize::from(width) * usize::from(height) * 4];
        for pixel in data.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&[0, 0, 0, 255]);
        }
        let index = (usize::from(y) * usize::from(width) + usize::from(x)) * 4;
        data[index..index + 4].copy_from_slice(&rgba);
        if screen.dimensions() != Some((width, height)) {
            assert!(screen.update(width, height, &data));
        } else {
            assert_eq!(screen.paint(width, height, &data, [x, y, x, y]), Some(true));
        }
        let _ = screen.take_damage(Some((width, height)));
    }

    #[test]
    fn d4_display_basis_after_refusal_alternative_and_reconnect() {
        let screen = Screen::default();
        let mut state = Topology::new(quad());
        screen.replace_layout(quad()).unwrap();
        let small = state.resize(402, 401).unwrap();
        state.pending = Some(small);
        let previous = reply(small.layout);
        state.finish((402, 401), Some(&previous), &screen).unwrap();
        let pair = Plan::new(Grid::Across, 1, Scale::ALL).unwrap().layout();
        state.pending = Some(state.select(pair.into()).unwrap());
        let mut invalid = reply(pair);
        invalid.monitors[0].flags = MonitorFlags::PRIMARY;
        let old = screen.id();
        assert_eq!(
            state.finish(pair.size(), Some(&invalid), &screen),
            Err(Failure::Display)
        );
        assert!(screen.id() == old);
        assert_eq!(state.pending.unwrap().layout, pair);
        assert_eq!(state.confirmed.basis, quad());
        let event = state.finish((402, 401), Some(&previous), &screen).unwrap();
        assert!(matches!(event, DisplayEvent::Refused { requested, .. } if requested == pair));
        assert!(state.pending.is_none());
        assert_eq!(screen.layout(), Some(small.layout));
        assert_eq!(screen.display_point(202, 201).unwrap().panel, 4);
        state.finish((402, 401), Some(&previous), &screen).unwrap();
        assert_eq!(
            state.resize(1280, 800).unwrap().layout,
            quad().resize_to(1280, 800).unwrap()
        );

        // The server chose an unrelated asymmetric pair. Its edges, not the
        // rejected request or the previous Quad, define future proportions.
        let mut panels = pair.resize_to(1000, 600).unwrap().panels().to_vec();
        panels[0].left = -400;
        panels[1].right = 599;
        panels[1].scale = 100;
        let alternative = Layout::new(&panels).unwrap();
        state.pending = Some(state.resize(1280, 800).unwrap());
        let event = state
            .finish(alternative.size(), Some(&reply(alternative)), &screen)
            .unwrap();
        assert_eq!(
            event,
            DisplayEvent::Alternative {
                layout: alternative
            }
        );
        assert_eq!(screen.layout(), Some(alternative));
        assert_eq!(
            state.resize(1280, 800).unwrap().layout.bounds(),
            (-512, 0, 767, 799)
        );
        assert!(state.pending.is_none());
        let fresh = Topology::new(Layout::default());
        assert_eq!(
            fresh.resize(1280, 800).unwrap().layout,
            Layout::single(1280, 800)
        );
        assert!(fresh.pending.is_none());
    }

    #[test]
    fn d4_display_live_edits_after_rounding() {
        let screen = Screen::default();
        let mut state = Topology::new(quad());
        let mut actual = quad();
        let mut basis = quad();
        for (width, height) in [(402, 401), (1282, 801), (402, 401)] {
            let next = state.resize(width, height).unwrap();
            actual = next.layout;
            state.pending = Some(next);
            state
                .finish(actual.size(), Some(&reply(actual)), &screen)
                .unwrap();
            assert_eq!(actual, basis.resize_to(width, height).unwrap());
        }
        use ptsr_model::rdp::LayoutEdit;
        for edit in 0..3 {
            let apply = |layout: Layout| match edit {
                0 => layout.with_primary(2).unwrap(),
                1 => layout.swap_identities(1, 2).unwrap(),
                _ => layout.remove(layout.top_left().unwrap()).unwrap(),
            };
            let action = match edit {
                0 => LayoutEdit::Primary(2),
                1 => LayoutEdit::Swap(1, 2),
                _ => LayoutEdit::Remove(actual.top_left().unwrap()),
            };
            let selection = LayoutSelection::relative(actual, action).unwrap();
            actual = apply(actual);
            basis = apply(basis);
            let next = state.select(selection).unwrap();
            assert_eq!(next.layout, actual);
            state.pending = Some(next);
            state
                .finish(actual.size(), Some(&reply(actual)), &screen)
                .unwrap();
            assert_eq!(screen.layout(), Some(actual));
            assert_eq!(
                state.resize(1280, 800).unwrap().layout,
                basis.resize_to(1280, 800).unwrap()
            );
        }
    }

    #[test]
    fn d4_display_height_only_keeps_odd_panel_offset() {
        let original = Layout::new(&[
            Panel {
                id: 1,
                left: 0,
                top: 0,
                right: 199,
                bottom: 199,
                primary: true,
                scale: 125,
            },
            Panel {
                id: 2,
                left: -101,
                top: 200,
                right: 498,
                bottom: 399,
                primary: false,
                scale: 150,
            },
        ])
        .unwrap();
        let edited = original
            .with_primary(2)
            .unwrap()
            .with_scale(2, Scale::Double)
            .unwrap();
        let screen = Screen::default();
        screen.replace_layout(original).unwrap();
        let mut state = Topology::new(original);
        state.pending = Some(state.select(edited.into()).unwrap());
        state
            .finish((600, 400), Some(&reply(edited)), &screen)
            .unwrap();
        let next = state.resize(600, 600).unwrap();
        let bytes = encode_pdu(next.layout).unwrap();
        let DisplayControlPdu::MonitorLayout(pdu) =
            ironrdp_core::decode::<DisplayControlPdu>(&bytes).unwrap()
        else {
            panic!()
        };
        let entries = pdu.monitors();
        assert_eq!(entries[0].position(), Some((101, -300)));
        assert_eq!(entries[0].dimensions(), (200, 300));
        assert_eq!(entries[0].desktop_scale_factor(), Some(125));
        assert!(entries[1].is_primary());
        assert_eq!(entries[1].desktop_scale_factor(), Some(200));

        state.pending = Some(next);
        assert!(matches!(
            state.finish((600, 400), Some(&reply(edited)), &screen),
            Ok(DisplayEvent::Refused { .. })
        ));
        assert_eq!(screen.layout(), Some(edited));
        assert_eq!(screen.display_point(100, 199), None);
        assert_eq!(screen.display_point(100, 200).unwrap().panel, 2);
        state.pending = Some(state.resize(600, 600).unwrap());
        let words = [2i32, 0, 0, 599, 299, 1, 101, -300, 300, -1, 0];
        let bytes: Vec<_> = words.into_iter().flat_map(i32::to_le_bytes).collect();
        let answer = ironrdp_core::decode::<MonitorLayoutPdu>(&bytes).unwrap();
        assert!(matches!(
            state.finish((600, 600), Some(&answer), &screen),
            Ok(DisplayEvent::Confirmed { .. })
        ));
        assert_eq!(screen.display_point(100, 299), None);
        assert_eq!(screen.display_point(101, 299).unwrap().x, 0);
        assert_eq!(screen.display_point(300, 299).unwrap().x, 199);
        assert_eq!(screen.display_point(301, 299), None);
        assert_eq!(screen.display_point(301, 300).unwrap().panel, 2);
        assert_eq!(screen.layout().unwrap().primary().unwrap().scale, 200);
    }

    #[test]
    fn d4_display_custom_geometry_and_dpi_blocks_preserve_missing_quadrant() {
        use ironrdp_core::{decode, encode_vec};
        let three = quad().remove(1).unwrap().with_primary(2).unwrap();
        let swapped = three.swap_identities(2, 3).unwrap();
        let edited = swapped.with_scale(3, Scale::Native).unwrap();
        assert_eq!(
            edited.with_scale(1, Scale::Large),
            Err(LayoutError::MissingPanel)
        );
        let screen = Screen::default();
        let mut state = Topology::new(Layout::default());
        for (layout, primary, scales) in [(three, 2, [125, 150, 200]), (edited, 3, [100, 125, 200])]
        {
            let (geo, dpi) = monitor_blocks(layout);
            let geo: ClientMonitorData = decode(&encode_vec(&geo).unwrap()).unwrap();
            let dpi: ClientMonitorExtendedData = decode(&encode_vec(&dpi).unwrap()).unwrap();
            assert_eq!(geo.monitors.len(), 3);
            assert_eq!(dpi.extended_monitors_info.len(), 3);
            for (i, (left, top)) in [(0, 0), (-1024, 768), (0, 768)].into_iter().enumerate() {
                let m = &geo.monitors[i];
                assert_eq!((m.left, m.top), (left, top));
                assert_eq!(m.flags.contains(MonitorFlags::PRIMARY), i == 0);
                assert_eq!(
                    dpi.extended_monitors_info[i].desktop_scale_factor,
                    scales[i]
                );
            }
            assert_eq!(
                accept_layout(layout, layout.size(), Some(&reply(quad()))),
                Err(Failure::Display)
            );
            state.pending = Some(state.select(layout.into()).unwrap());
            let event = state
                .finish(layout.size(), Some(&reply(layout)), &screen)
                .unwrap();
            assert!(matches!(event, DisplayEvent::Confirmed { .. }));
            assert_eq!(screen.layout(), Some(layout));
            assert_eq!(screen.display_point(50, 50), None);
            assert_eq!(screen.display_point(1024, 0).unwrap().panel, primary);
        }
    }

    #[test]
    fn d4_display_fitted_quad_after_pair_refusal() {
        let screen = Screen::default();
        let single = Layout::default();
        let mut state = Topology::new(single);
        screen.replace_layout(single).unwrap();
        let pair = Plan::new(Grid::Across, 1, Scale::ALL).unwrap().layout();
        state.pending = Some(state.select(pair.into()).unwrap());
        let event = state
            .finish(single.size(), Some(&reply(single)), &screen)
            .unwrap();
        assert!(matches!(event, DisplayEvent::Refused { requested, .. } if requested == pair));
        let next = state
            .select(LayoutSelection {
                basis: quad(),
                viewport: Some((1280, 800)),
                edit: None,
            })
            .unwrap();
        let bytes = encode_pdu(next.layout).unwrap();
        let DisplayControlPdu::MonitorLayout(pdu) = ironrdp_core::decode(&bytes).unwrap() else {
            panic!()
        };
        assert_eq!(pdu.desktop_size(), (1280, 800));
        assert_eq!(pdu.monitors()[0].position(), Some((-640, -400)));
        assert_eq!(screen.layout(), Some(single));
        let old = screen.id();
        state.pending = Some(next);
        let expected = quad().resize_to(1280, 800).unwrap();
        let event = state
            .finish(expected.size(), Some(&reply(expected)), &screen)
            .unwrap();
        assert!(matches!(event, DisplayEvent::Confirmed { .. }));
        assert!(state.pending.is_none());
        assert_eq!(screen.layout(), Some(expected));
        assert_seam_damage(&screen, &old);
    }

    #[test]
    fn d4_display_relative_edits_after_resize_reply() {
        use ptsr_model::rdp::LayoutEdit;
        let screen = Screen::default();
        for accepted in [false, true] {
            for edit in [
                LayoutEdit::Single,
                LayoutEdit::Primary(2),
                LayoutEdit::Swap(1, 2),
                LayoutEdit::Remove(1),
            ] {
                let mut state = Topology::new(quad());
                let small = state.resize(402, 401).unwrap();
                state.pending = Some(small);
                state
                    .finish(small.layout.size(), Some(&reply(small.layout)), &screen)
                    .unwrap();
                let large = state.resize(1280, 800).unwrap();
                state.pending = Some(large);
                let queued = LayoutSelection::relative(small.layout, edit).unwrap();
                let answer = if accepted { large.layout } else { small.layout };
                let event = state
                    .finish(answer.size(), Some(&reply(answer)), &screen)
                    .unwrap();
                assert_eq!(matches!(event, DisplayEvent::Confirmed { .. }), accepted);
                assert_eq!(matches!(event, DisplayEvent::Refused { .. }), !accepted);
                // A preset with the same preview is still an absolute request.
                assert_eq!(
                    state.select(queued.basis.into()).unwrap().layout,
                    queued.basis
                );
                let next = state.select(queued).unwrap();
                assert_eq!(next.layout.size(), answer.size());
                let expected = match edit {
                    LayoutEdit::Single => Layout::single(answer.size().0, answer.size().1),
                    LayoutEdit::Primary(id) => answer.with_primary(id).unwrap(),
                    LayoutEdit::Swap(a, b) => answer.swap_identities(a, b).unwrap(),
                    LayoutEdit::Remove(id) => answer.remove(id).unwrap(),
                };
                assert_eq!(
                    encode_pdu(next.layout).unwrap(),
                    encode_pdu(expected).unwrap()
                );
                state.pending = Some(next);
                state
                    .finish(expected.size(), Some(&reply(expected)), &screen)
                    .unwrap();
                assert_eq!(screen.layout(), Some(expected));
                assert_eq!(
                    state.resize(1282, 801).unwrap().layout,
                    edit.apply(quad()).unwrap().resize_to(1282, 801).unwrap()
                );
                if edit == LayoutEdit::Remove(1) {
                    assert!(screen.display_point(50, 50).is_none());
                    assert!(matches!(
                        state.select(queued),
                        Err(LayoutError::MissingPanel)
                    ));
                }
            }
        }
    }

    #[test]
    fn d4_display_single_tracks_reply_not_previous_bitmap() {
        use super::super::publish_for;
        for accepted in [false, true] {
            let screen = Screen::default();
            let mut state = Topology::new(quad());
            let small = state.resize(402, 401).unwrap();
            state.pending = Some(small);
            state
                .finish(small.layout.size(), Some(&reply(small.layout)), &screen)
                .unwrap();
            assert!(screen.update(402, 401, &[7, 8, 9, 255].repeat(402 * 401)));
            let old = screen.id();
            let large = state.resize(1280, 800).unwrap();
            state.pending = Some(large);
            let queued =
                LayoutSelection::relative(small.layout, ptsr_model::rdp::LayoutEdit::Single)
                    .unwrap();
            let answer = if accepted { large.layout } else { small.layout };
            state
                .finish(answer.size(), Some(&reply(answer)), &screen)
                .unwrap();
            let next = state.select(queued).unwrap();
            let (w, h) = answer.size();
            assert_eq!(next.layout, Layout::single(w, h));
            let bytes = encode_pdu(next.layout).unwrap();
            let DisplayControlPdu::MonitorLayout(pdu) = ironrdp_core::decode(&bytes).unwrap()
            else {
                panic!()
            };
            assert_eq!(pdu.desktop_size(), (u32::from(w), u32::from(h)));
            assert_eq!(pdu.monitors().len(), 1);
            assert!(pdu.monitors()[0].is_primary());
            assert_eq!(
                state
                    .select(Layout::single(402, 401).into())
                    .unwrap()
                    .layout
                    .size(),
                (402, 401)
            );
            let later = LayoutSelection {
                viewport: Some((1120, 720)),
                ..queued
            };
            assert_eq!(state.select(later).unwrap().layout.size(), (1120, 720));
            state.pending = Some(next);
            state
                .finish((w, h), Some(&reply(next.layout)), &screen)
                .unwrap();
            assert_eq!(screen.layout(), Some(Layout::single(w, h)));
            let live = screen.id();
            let mut frame = [0u8, 0, 0, 255].repeat(usize::from(w) * usize::from(h));
            let area = [0, 0, w - 1, h - 1];
            assert!(!publish_for(&screen, &old, (w, h), &frame, area).unwrap());
            let points = [(w / 2 - 1, h / 2 - 1), (w / 2, h / 2), (w - 1, h - 1)];
            for ((x, y), color) in points.into_iter().zip([51u8, 92, 147]) {
                assert_eq!(screen.display_point(x, y).unwrap().panel, 1);
                let offset = (usize::from(y) * usize::from(w) + usize::from(x)) * 4;
                frame[offset..offset + 4].copy_from_slice(&[color, 29, 79, 255]);
            }
            assert!(publish_for(&screen, &live, (w, h), &frame, area).unwrap());
            let damage = screen.take_damage_for(&live, None);
            assert_eq!(damage.len(), 1);
            assert!(
                damage[0].2.rgba.as_ref() == frame.as_slice(),
                "published RGBA differs"
            );
        }
    }

    #[test]
    fn d4_display_primary_queued_during_resize() {
        let screen = Screen::default();
        let mut state = Topology::new(quad());
        let small = state.resize(402, 401).unwrap();
        state.pending = Some(small);
        state
            .finish((402, 401), Some(&reply(small.layout)), &screen)
            .unwrap();
        assert!(screen.update(402, 401, &[7, 8, 9, 255].repeat(402 * 401)));
        let old = screen.id();
        let large = state.resize(1280, 800).unwrap();
        state.pending = Some(large);
        let queued = LayoutSelection::relative(
            screen.layout().unwrap(),
            ptsr_model::rdp::LayoutEdit::Primary(2),
        )
        .unwrap();
        assert_eq!(queued.target().size(), (402, 401));
        state
            .finish((1280, 800), Some(&reply(large.layout)), &screen)
            .unwrap();
        assert!(screen.dimensions().is_none());
        let next = state.select(queued).unwrap();
        let bytes = encode_pdu(next.layout).unwrap();
        let DisplayControlPdu::MonitorLayout(pdu) = ironrdp_core::decode(&bytes).unwrap() else {
            panic!()
        };
        assert_eq!(pdu.desktop_size(), (1280, 800));
        assert_eq!(pdu.monitors()[1].position(), Some((0, 0)));
        assert!(pdu.monitors()[1].is_primary());
        let expected = large.layout.with_primary(2).unwrap();
        assert_eq!(next.layout, expected);
        assert_eq!(next.basis, quad().with_primary(2).unwrap());
        state.pending = Some(next);
        state
            .finish(expected.size(), Some(&reply(expected)), &screen)
            .unwrap();
        assert_eq!(screen.layout(), Some(expected));
        assert_eq!(screen.display_point(640, 400).unwrap().panel, 4);
        assert_seam_damage(&screen, &old);
    }

    #[test]
    fn d4_display_two_confirmed_sizes_preserve_seam() {
        use super::super::publish_for;
        let screen = Screen::default();
        let mut topology = Topology::new(Layout::default());
        screen.replace_layout(topology.confirmed.layout).unwrap();
        let selection = LayoutSelection {
            basis: quad(),
            viewport: Some((402, 401)),
            edit: None,
        };
        let first = selection.target();
        topology.pending = Some(topology.select(selection).unwrap());
        let event = topology
            .finish(first.size(), Some(&reply(first)), &screen)
            .unwrap();
        assert!(matches!(event, DisplayEvent::Confirmed { .. }));
        assert_eq!(screen.layout(), Some(first));
        let old = screen.id();
        let frame = [7, 8, 9, 255].repeat(402 * 401);
        assert!(publish_for(&screen, &old, first.size(), &frame, [0, 0, 401, 400]).unwrap());
        assert_eq!(screen.dimensions(), Some((402, 401)));
        let next = topology.resize(1280, 800).unwrap();
        let second = next.layout;
        let direct = quad().resize_to(1280, 800).unwrap();
        let bytes = encode_pdu(second).unwrap();
        let DisplayControlPdu::MonitorLayout(pdu) = ironrdp_core::decode(&bytes).unwrap() else {
            panic!()
        };
        assert_eq!(pdu.monitors()[0].position(), Some((-640, -400)));
        assert_eq!(bytes, encode_pdu(direct).unwrap());
        assert_eq!(screen.layout(), Some(first));
        topology.pending = Some(next);
        let event = topology
            .finish(second.size(), Some(&reply(second)), &screen)
            .unwrap();
        assert!(matches!(event, DisplayEvent::Confirmed { .. }));
        assert_eq!(topology.confirmed.basis, quad());
        assert_eq!(screen.layout(), Some(direct));
        assert!(screen.dimensions().is_none());
        assert_seam_damage(&screen, &old);
    }

    fn assert_seam_damage(screen: &Screen, old: &ptsr_model::rdp::ScreenId) {
        use super::super::publish_for;
        let second = screen.layout().unwrap();
        assert_eq!(
            second.bounds(),
            match second.primary().unwrap().id {
                2 => (-640, 0, 639, 799),
                4 => (-640, -400, 639, 399),
                _ => panic!(),
            }
        );
        let live = screen.id();
        let mut frame = vec![0; 1280 * 800 * 4];
        let area = [639, 399, 640, 400];
        assert!(*old != live);
        assert!(!publish_for(screen, old, second.size(), &frame, area).unwrap());
        assert!(publish_for(screen, &live, second.size(), &frame, area).unwrap());
        screen.take().unwrap();
        let marks = [1, 2, 3, 4].map(|id| [id, 55, 66, 255]);
        for (i, mark) in marks.iter().enumerate() {
            let x = 639 + i % 2;
            let y = 399 + i / 2;
            let point = screen.display_point(x as u16, y as u16).unwrap();
            assert_eq!(point.panel, mark[0]);
            let offset = (y * 1280 + x) * 4;
            frame[offset..offset + 4].copy_from_slice(mark);
        }
        assert!(publish_for(screen, &live, second.size(), &frame, area).unwrap());
        let damage = screen.take_damage_for(&live, Some(second.size()));
        assert_eq!(damage.len(), 1);
        assert_eq!(damage[0].1, [639, 399]);
        assert_eq!(damage[0].2.rgba.as_ref(), marks.as_flattened());
    }

    #[test]
    fn d4_display_same_canvas_finalization_and_pixels() {
        use super::super::{publish_for, resize_target};
        let screen = Screen::default();
        let single = Layout::single(1280, 800);
        let pair = Plan::new(Grid::Across, 1, Scale::ALL).unwrap().layout();
        let pair = resize_target(pair, 1280, 800).unwrap();
        let four = resize_target(quad(), 1280, 800).unwrap();
        let mut selection = LayoutSelection {
            basis: quad(),
            viewport: Some((402, 401)),
            edit: None,
        };
        assert_eq!(selection.target().size(), (402, 401));
        selection.viewport = Some((1280, 800));
        let queued = selection.target();
        assert_eq!(queued.bounds(), (-640, -400, 639, 399));
        assert_eq!(queued, four);
        let moved = four.with_primary(2).unwrap();
        let mut current = single;
        screen.replace_layout(single).unwrap();
        let mut pixels = vec![0; 1280 * 800 * 4];
        for (requested, actual, owners) in [
            (pair, single, [1, 1, 1, 1]),
            (queued, four, [1, 2, 3, 4]),
            (pair, pair, [1, 2, 1, 2]),
            (queued, pair, [1, 2, 1, 2]),
            (single, single, [1, 1, 1, 1]),
            (pair, pair, [1, 2, 1, 2]),
            (four, four, [1, 2, 3, 4]),
            (moved, moved, [1, 2, 3, 4]),
            (single, moved, [1, 2, 3, 4]),
            (pair, pair, [1, 2, 1, 2]),
            (single, single, [1, 1, 1, 1]),
        ] {
            let bytes = encode_pdu(requested).unwrap();
            let DisplayControlPdu::MonitorLayout(pdu) = ironrdp_core::decode(&bytes).unwrap()
            else {
                panic!()
            };
            assert_eq!(pdu.desktop_size(), (1280, 800));
            assert_eq!(pdu.monitors().len(), requested.len());
            for (entry, panel) in pdu.monitors().iter().zip(requested.panels()) {
                assert_eq!(entry.position(), Some((panel.left, panel.top)));
                assert_eq!(entry.desktop_scale_factor(), Some(panel.scale));
                assert_eq!(entry.is_primary(), panel.primary);
            }
            let old = screen.id();
            let mut pending = Some(requested);
            let mut response = reply(actual);
            response.monitors.reverse();
            let event = finish_reactivation(
                &mut current,
                &mut pending,
                (1280, 800),
                Some(&response),
                &screen,
            )
            .unwrap();
            if requested == actual {
                assert!(
                    matches!(event, DisplayEvent::Confirmed { layout, .. } if layout == actual)
                );
            } else {
                assert!(matches!(event, DisplayEvent::Refused { .. }));
            }
            assert!(pending.is_none());
            assert_eq!(screen.layout(), Some(actual));
            assert_eq!(screen.dimensions(), None);
            let area = [639, 399, 640, 400];
            assert!(!publish_for(&screen, &old, actual.size(), &pixels, area).unwrap());
            pixels.fill(0);
            let live = screen.id();
            assert!(publish_for(&screen, &live, actual.size(), &pixels, area).unwrap());
            let frame = screen.take().unwrap();
            assert_eq!((frame.width, frame.height), (1280, 800));
            for (i, owner) in owners.into_iter().enumerate() {
                let x = 639 + i % 2;
                let y = 399 + i / 2;
                let point = screen.display_point(x as u16, y as u16).unwrap();
                assert_eq!(point.panel, owner);
                assert_eq!(point.generation, screen.generation());
                pixels[(y * 1280 + x) * 4] = owner;
            }
            assert!(publish_for(&screen, &live, actual.size(), &pixels, area).unwrap());
            let damage = screen.take_damage_for(&live, Some(actual.size()));
            assert_eq!(damage.len(), 1);
            assert_eq!(damage[0].1, [639, 399]);
            let tile = &damage[0].2;
            assert_eq!((tile.width, tile.height), (2, 2));
            let expected = owners.map(|owner| [owner, 0, 0, 255]);
            assert_eq!(tile.rgba.as_ref(), expected.as_flattened());
        }
    }

    #[test]
    fn d4_display_late_decoder_and_crossing_damage() {
        use super::super::publish_for;
        let layout = quad().resize_to(400, 400).unwrap();
        let screen = Screen::default();
        screen
            .replace_layout(layout.with_primary(1).unwrap())
            .unwrap();
        let stale = screen.id();
        let mut current = screen.layout().unwrap();
        finish_reactivation(
            &mut current,
            &mut Some(layout),
            layout.size(),
            Some(&reply(layout)),
            &screen,
        )
        .unwrap();
        let index = |x: usize, y: usize| (400 * y + x) * 4;
        let corners = [(0, 0), (399, 0), (0, 399), (399, 399)];
        let mut data = vec![0; 400 * 400 * 4];
        for (i, (x, y)) in corners.into_iter().enumerate() {
            data[index(x, y)] = i as u8 + 1;
        }
        let live = screen.id();
        assert!(publish_for(&screen, &live, layout.size(), &data, [0, 0, 399, 399]).unwrap());
        assert!(screen.take_damage_for(&stale, None).is_empty());
        let mut expected = screen.take().unwrap();
        for (i, (x, y)) in corners.into_iter().enumerate() {
            assert_eq!(expected.rgba[index(x, y)], i as u8 + 1);
            assert_eq!(
                screen.display_point(x as u16, y as u16).unwrap().panel,
                i as u8 + 1
            );
        }
        data.fill(77);
        assert!(!publish_for(&screen, &stale, layout.size(), &data, [0, 0, 399, 399]).unwrap());
        assert!(screen.take().is_none());
        assert!(publish_for(&screen, &live, layout.size(), &data, [199, 199, 200, 200]).unwrap());
        for y in 199..=200 {
            for x in 199..=200 {
                let start = index(x, y);
                expected.rgba[start..start + 3].fill(77);
            }
        }
        assert!(screen.take().unwrap().rgba == expected.rgba);
        let reconnect = Screen::default();
        reconnect.replace_layout(layout).unwrap();
        assert!(!publish_for(&reconnect, &stale, layout.size(), &data, [0, 0, 399, 399]).unwrap());
        assert!(reconnect.take().is_none());
    }

    #[test]
    fn d4_display_reactivation_alternative_and_surviving_panel() {
        let pair = Plan::new(Grid::Across, 0, Scale::ALL).unwrap().layout();
        let mut current = pair;
        let screen = Screen::default();
        screen.replace_layout(current).unwrap();
        let mut pending = Some(quad());
        let single = Layout::single(1024, 768);
        let mut bad = reply(pair);
        bad.monitors[1].flags = MonitorFlags::PRIMARY;
        assert_eq!(
            finish_reactivation(&mut current, &mut pending, pair.size(), Some(&bad), &screen),
            Err(Failure::Display)
        );
        assert_eq!(screen.layout(), Some(pair));
        assert_eq!(pending, Some(quad()));
        assert_eq!(
            finish_reactivation(
                &mut current,
                &mut pending,
                single.size(),
                Some(&reply(single)),
                &screen
            ),
            Ok(DisplayEvent::Alternative { layout: single })
        );
        assert_eq!(screen.layout(), Some(single));
        assert!(pending.is_none());
        for next in [pair, pair.remove(1).unwrap()] {
            finish_reactivation(
                &mut current,
                &mut Some(next),
                next.size(),
                Some(&reply(next)),
                &screen,
            )
            .unwrap();
        }
        let resized = super::super::resize_target(current, 1280, 800).unwrap();
        let bytes = encode_pdu(resized).unwrap();
        let DisplayControlPdu::MonitorLayout(pdu) = ironrdp_core::decode(&bytes).unwrap() else {
            panic!()
        };
        assert_eq!(pdu.monitors()[0].desktop_scale_factor(), Some(125));
        finish_reactivation(
            &mut current,
            &mut Some(resized),
            resized.size(),
            None,
            &screen,
        )
        .unwrap();
        assert_eq!(screen.display_point(1279, 799).unwrap().panel, 2);
        assert_eq!(current.primary().unwrap().scale, 125);
    }

    #[test]
    fn p7_display_matrix_real_pdu_capabilities_confirm_refuse_and_rotate() {
        let single = Layout::single(1024, 768);
        let across = Layout::from_plan(
            Plan::new(
                Grid::Across,
                0,
                [Scale::Native, Scale::Medium, Scale::Large, Scale::Double],
            )
            .unwrap(),
        );
        let quad_layout = quad();
        let permuted = quad_layout.swap_identities(1, 2).unwrap();
        let removed = quad_layout.remove(1).unwrap();

        // Every request is validated against server capabilities before it can
        // reach the wire; multi-monitor is never silently replaced by one panel.
        let caps = DisplayControlCapabilities::new(4, 3840, 2400).unwrap();
        for layout in [single, across, quad_layout, permuted, removed] {
            assert_eq!(validate_request(layout, &caps), Ok(()));
            let bytes = encode_pdu(layout).unwrap();
            let DisplayControlPdu::MonitorLayout(pdu) =
                ironrdp_core::decode::<DisplayControlPdu>(&bytes).unwrap()
            else {
                panic!("expected monitor layout PDU");
            };
            assert_eq!(pdu.monitors().len(), layout.len());
            assert_eq!(
                pdu.desktop_size(),
                (u32::from(layout.size().0), u32::from(layout.size().1))
            );
            for (entry, panel) in pdu.monitors().iter().zip(layout.panels()) {
                assert_eq!(entry.position(), Some((panel.left, panel.top)));
                assert_eq!(
                    entry.dimensions(),
                    (u32::from(panel.width()), u32::from(panel.height()))
                );
                assert_eq!(entry.desktop_scale_factor(), Some(panel.scale));
                assert_eq!(entry.is_primary(), panel.primary);
            }
        }
        let one = DisplayControlCapabilities::new(1, 3840, 2400).unwrap();
        assert_eq!(validate_request(across, &one), Err(LayoutError::TooMany));
        let small = DisplayControlCapabilities::new(4, 1024, 700).unwrap();
        assert_eq!(
            validate_request(quad_layout, &small),
            Err(LayoutError::TooLarge)
        );

        // Live matrix: 1 -> 2 -> Quad -> permutation -> removed top-left ->
        // refusal -> single. Every confirmation rotates the Screen generation
        // and excludes old pixels.
        let screen = Screen::default();
        screen.replace_layout(single).unwrap();
        let first_id = screen.id();
        let mut current = single;
        let first_generation = screen.generation();
        paint_marker(&screen, 1024, 768, 10, 20, [201, 11, 12, 255]);

        let mut pending = Some(across);
        let event = finish_reactivation(
            &mut current,
            &mut pending,
            across.size(),
            Some(&reply(across)),
            &screen,
        )
        .unwrap();
        assert!(matches!(
            event,
            DisplayEvent::Confirmed { layout, .. } if layout == across
        ));
        assert_eq!(current, across);
        assert!(screen.generation() > first_generation);
        assert!(
            screen.id() != first_id,
            "confirmation rotates the D1 identity"
        );
        assert!(
            screen.take().is_none(),
            "confirmation invalidates old pixels"
        );
        let second_generation = screen.generation();

        // An old frame/request before reactivation does not confirm anything.
        pending = Some(quad());
        paint_marker(&screen, 2048, 768, 100, 100, [1, 2, 3, 255]);
        assert_eq!(current, across);
        assert_eq!(screen.layout(), Some(across));
        assert_eq!(screen.generation(), second_generation);
        assert!(pending.is_some());

        let event = finish_reactivation(
            &mut current,
            &mut pending,
            quad_layout.size(),
            Some(&reply(quad_layout)),
            &screen,
        )
        .unwrap();
        assert!(matches!(event, DisplayEvent::Confirmed { layout, .. } if layout == quad_layout));
        assert_eq!(current, quad_layout);
        assert!(screen.take().is_none());

        // After activation, the fresh decoder starts blank; one narrow strip
        // across the internal seam reaches both panels as a partial update.
        let (qw, qh) = quad_layout.size();
        let mut frame = vec![0u8; usize::from(qw) * usize::from(qh) * 4];
        for px in frame.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        assert_eq!(screen.paint(qw, qh, &frame, [0, 0, 0, 0]), Some(true));
        let _ = screen.take_damage(None);
        for y in 100u16..=103 {
            for x in 1022u16..=1026 {
                let index = (usize::from(y) * usize::from(qw) + usize::from(x)) * 4;
                frame[index..index + 4].copy_from_slice(&[190, 40, 70, 255]);
            }
        }
        assert_eq!(
            screen.paint(qw, qh, &frame, [1022, 100, 1026, 103]),
            Some(true)
        );
        let damage = screen.take_damage(Some((qw, qh)));
        assert_eq!(damage.len(), 1);
        assert_eq!(damage[0].1, [1022, 100]);
        assert_eq!((damage[0].2.width, damage[0].2.height), (5, 4));
        assert_eq!(&damage[0].2.rgba[..4], &[190, 40, 70, 255]);
        assert_eq!(&damage[0].2.rgba[8..12], &[190, 40, 70, 255]);

        // Permutation has identical bounding size and rectangles.
        pending = Some(permuted);
        let event = finish_reactivation(
            &mut current,
            &mut pending,
            permuted.size(),
            Some(&reply(permuted)),
            &screen,
        )
        .unwrap();
        assert!(matches!(event, DisplayEvent::Confirmed { layout, .. } if layout == permuted));
        assert_eq!(current, permuted);
        let p_before = screen.display_point(10, 10).unwrap();
        assert_eq!(p_before.generation, screen.generation());
        assert_eq!(screen.display_point(10, 10).unwrap().panel, p_before.panel);
        assert_ne!(
            quad_layout.at(10, 10).map(|p| p.panel),
            permuted.at(10, 10).map(|p| p.panel)
        );

        // Removing the upper-left panel keeps the remaining three in place
        // and maps the hole to None.
        pending = Some(removed);
        let event = finish_reactivation(
            &mut current,
            &mut pending,
            removed.size(),
            Some(&reply(removed)),
            &screen,
        )
        .unwrap();
        assert!(matches!(event, DisplayEvent::Confirmed { layout, .. } if layout == removed));
        assert_eq!(current, removed);
        assert_eq!(screen.display_point(100, 100), None);
        assert!(screen.display_point(1500, 1000).is_some());

        // Server finalized the previous topology: the request is refused, the
        // previous layout remains authoritative, and the reactivation still
        // rotates generation / clears old pixels.
        paint_marker(&screen, 2048, 1536, 1500, 1000, [99, 88, 77, 255]);
        let before = screen.generation();
        pending = Some(single);
        let event = finish_reactivation(
            &mut current,
            &mut pending,
            removed.size(),
            Some(&reply(removed)),
            &screen,
        )
        .unwrap();
        assert_eq!(
            event,
            DisplayEvent::Refused {
                requested: single,
                reason: LayoutError::NotConfirmed
            }
        );
        assert_eq!(current, removed);
        assert!(pending.is_none());
        assert_eq!(screen.layout(), Some(removed));
        assert!(screen.generation() > before);
        assert!(screen.take().is_none());

        // Final single transition confirms by exact size without a monitor list.
        pending = Some(single);
        let event =
            finish_reactivation(&mut current, &mut pending, single.size(), None, &screen).unwrap();
        assert!(matches!(event, DisplayEvent::Confirmed { layout, .. } if layout == single));
        assert_eq!(current, single);
        assert!(screen.display_point(10, 10).is_some());

        // Reconnect creates a fresh Screen with a new identity/generation.
        let reconnect = Screen::default();
        reconnect.replace_layout(single).unwrap();
        assert!(reconnect.id() != screen.id());
        assert!(reconnect.layout().is_some());
    }

    fn duplicate_reply(layout: Layout) -> MonitorLayoutPdu {
        let mut words = vec![layout.len() as i32];
        let panels = layout.panels();
        for (index, panel) in panels.iter().enumerate() {
            let source = if index + 1 == panels.len() {
                panels[0]
            } else {
                *panel
            };
            words.extend([
                source.left,
                source.top,
                source.right,
                source.bottom,
                i32::from(source.primary),
            ]);
        }
        let bytes: Vec<u8> = words.into_iter().flat_map(i32::to_le_bytes).collect();
        ironrdp_core::decode::<MonitorLayoutPdu>(&bytes).unwrap()
    }

    #[test]
    fn p7_display_finish_rejects_unlisted_or_duplicate_server_panels() {
        let quad = quad();
        let removed = quad.remove(1).unwrap();
        let mut current = quad;
        let mut pending = Some(removed);
        let bad_reply = duplicate_reply(removed);
        assert_eq!(
            finish_reactivation(
                &mut current,
                &mut pending,
                removed.size(),
                Some(&bad_reply),
                &Screen::default()
            ),
            Err(Failure::Display)
        );
        // Server finalized the old layout while the pending request differs:
        // explicit refusal, current layout stays authoritative.
        let mut current = quad;
        let mut pending = Some(Layout::single(1024, 768));
        let old_reply = reply(quad);
        let event = finish_reactivation(
            &mut current,
            &mut pending,
            quad.size(),
            Some(&old_reply),
            &Screen::default(),
        )
        .unwrap();
        assert!(matches!(event, DisplayEvent::Refused { .. }));
        assert_eq!(current, quad);
        // A panel with an odd width is refused before encoding.
        let bad = Layout::new(&[Panel {
            id: 1,
            left: 0,
            top: 0,
            right: 200,
            bottom: 200,
            primary: true,
            scale: 100,
        }]);
        assert_eq!(bad, Err(LayoutError::OddWidth));
        let bad = Layout::new(&[
            Panel {
                id: 1,
                left: 0,
                top: 0,
                right: 1023,
                bottom: 767,
                primary: true,
                scale: 100,
            },
            Panel {
                id: 2,
                left: 0,
                top: 0,
                right: 1023,
                bottom: 767,
                primary: false,
                scale: 100,
            },
        ]);
        assert_eq!(bad, Err(LayoutError::Overlap));
    }
}
