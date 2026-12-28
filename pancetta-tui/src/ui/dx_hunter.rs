use super::need_display::{atno_style, band_marker, lotw_suffix, need_marker, needed_style};
use anyhow::Result;
use pancetta_core::time::UtcTimestamp;
use ratatui::{
    layout::{Constraint, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Cell, Row, Table, TableState},
    Frame,
};

use super::{create_panel_block, format_bearing, format_distance, format_time_ago};
use crate::app::{ActivePanel, App, DxStation, SpotSource};

/// Format the DX Hunter SNR cell. A pure NETWORK spot that carried no SNR
/// stores `snr: 0`, which is indistinguishable from a real 0 dB — render that
/// case as "---" so a missing value isn't read as a strong-but-zero signal.
/// Local (and Both) spots always carry a measured SNR and render with a sign.
fn format_dx_snr(source: &SpotSource, snr: i32, best_snr_network: Option<i32>) -> String {
    if *source == SpotSource::Network && best_snr_network.is_none() {
        "---".to_string()
    } else {
        format!("{snr:+}")
    }
}

/// Row-highlight marker for the selected station. Also part of the column
/// budget in [`visible_columns`] (PAN-88, D4).
const HIGHLIGHT_SYMBOL: &str = "▶ ";

/// Single source of truth for DX Hunter's column set (PAN-88), mirroring
/// Band Activity's `BandActivityColumn`: the header, the widths and every
/// row's cells derive from [`visible_columns`], so they can't drift apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DxHunterColumn {
    Src,
    Call,
    Band,
    Entity,
    Grid,
    Snr,
    Rarity,
    Rpt,
    Last,
    Pri,
    Why,
}

impl DxHunterColumn {
    /// Display order (left to right).
    pub(super) const ALL: [DxHunterColumn; 11] = [
        DxHunterColumn::Src,
        DxHunterColumn::Call,
        DxHunterColumn::Band,
        DxHunterColumn::Entity,
        DxHunterColumn::Grid,
        DxHunterColumn::Snr,
        DxHunterColumn::Rarity,
        DxHunterColumn::Rpt,
        DxHunterColumn::Last,
        DxHunterColumn::Pri,
        DxHunterColumn::Why,
    ];

    /// The order columns join as the panel widens: the call (with its need
    /// markers), its band (PAN-345: cluster spots span every band), what
    /// entity it is, how strong it is and how much pancetta wants it come
    /// first; `Src`/`Rpt` are diagnostics. Freshness is already shown by
    /// dimming stale rows, so `Last` can wait for room.
    const PRIORITY: [DxHunterColumn; 11] = [
        DxHunterColumn::Call,
        DxHunterColumn::Band,
        DxHunterColumn::Entity,
        DxHunterColumn::Snr,
        DxHunterColumn::Pri,
        DxHunterColumn::Last,
        DxHunterColumn::Rarity,
        DxHunterColumn::Grid,
        DxHunterColumn::Rpt,
        DxHunterColumn::Src,
        DxHunterColumn::Why,
    ];

    pub(super) fn header(self) -> &'static str {
        match self {
            DxHunterColumn::Src => "Src",
            DxHunterColumn::Call => "Call",
            DxHunterColumn::Band => "Band",
            DxHunterColumn::Entity => "Entity",
            DxHunterColumn::Grid => "Grid",
            DxHunterColumn::Snr => "SNR",
            DxHunterColumn::Rarity => "Rarity",
            DxHunterColumn::Rpt => "Rpt",
            DxHunterColumn::Last => "Last",
            DxHunterColumn::Pri => "Pri",
            DxHunterColumn::Why => "Why",
        }
    }

    fn width(self) -> Constraint {
        match self {
            DxHunterColumn::Src => Constraint::Length(4),
            // !/+ need + ★ markers + up to ~8 chars.
            DxHunterColumn::Call => Constraint::Length(12),
            // "160m", "70cm" and the "Band" heading, whole (PAN-345).
            DxHunterColumn::Band => Constraint::Length(5),
            // Flexes into the freed Freq space.
            DxHunterColumn::Entity => Constraint::Min(8),
            DxHunterColumn::Grid => Constraint::Length(5),
            DxHunterColumn::Snr => Constraint::Length(4),
            DxHunterColumn::Rarity => Constraint::Length(9),
            DxHunterColumn::Rpt => Constraint::Length(3),
            DxHunterColumn::Last => Constraint::Length(5),
            DxHunterColumn::Pri => Constraint::Length(4),
            DxHunterColumn::Why => Constraint::Min(24),
        }
    }

    /// The narrowest this column is ever drawn (its `Length`/`Min`).
    fn min_width(self) -> u16 {
        match self.width() {
            Constraint::Length(n) | Constraint::Min(n) => n,
            _ => 0,
        }
    }
}

/// Columns shown in a DX Hunter panel `width` columns wide (PAN-88).
///
/// D3, prefix rule: walk [`DxHunterColumn::PRIORITY`], adding each column's
/// minimum width plus 1 of spacing, and stop at the first that doesn't fit —
/// monotonic, so widening never removes a column, and no heading is ever
/// squeezed to a stub. D4: the budget always reserves the highlight marker's
/// width (besides the 2 borders) so the set doesn't jump when the operator
/// Tabs into the panel. `Call` is always shown. Returned in display order.
pub(super) fn visible_columns(width: u16) -> Vec<DxHunterColumn> {
    let budget = width
        .saturating_sub(2)
        .saturating_sub(Span::raw(HIGHLIGHT_SYMBOL).width() as u16);
    let n = super::bar_fit::prefix_fit(
        DxHunterColumn::PRIORITY.iter().map(|c| c.min_width()),
        budget,
    )
    .max(1);
    let shown = &DxHunterColumn::PRIORITY[..n];
    DxHunterColumn::ALL
        .into_iter()
        .filter(|c| shown.contains(c))
        .collect()
}

/// The same logical range drives formatting, highlighting and click translation.
pub(crate) fn viewport(
    area: Rect,
    selected: usize,
    active: bool,
    len: usize,
) -> std::ops::Range<usize> {
    let capacity = area.height.saturating_sub(3) as usize;
    let selected = selected.min(len.saturating_sub(1));
    let start = if active && capacity > 0 {
        selected.saturating_sub(capacity - 1)
    } else {
        0
    };
    start..start.saturating_add(capacity).min(len)
}

#[cfg(test)]
thread_local! { static FORMATTED_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

pub fn render_dx_hunter(f: &mut Frame<'_>, area: Rect, app: &App) -> Result<()> {
    let is_active = matches!(app.active_panel, ActivePanel::DxHunter);
    let block = create_panel_block("DX Hunter", is_active, app);

    // Prepare table data
    // "Freq" is not shown; each row's "Band" (PAN-345) says where it is, and
    // the DXCC "Entity" is what the operator scans for. PAN-88: narrow panels
    // show fewer, whole columns (see `visible_columns`).
    let columns = visible_columns(area.width);
    let now = crate::render_time::now();
    let header_cells = columns
        .iter()
        .map(|c| Cell::from(c.header()).style(app.theme.title.add_modifier(Modifier::BOLD)));

    let header = Row::new(header_cells).height(1).bottom_margin(0);

    // Selection remains a logical index into this complete sorted list.
    // Only the shared viewport is formatted, with a relative TableState index.
    let dx_list: Vec<&DxStation> = app.displayed_dx_stations();
    let range = viewport(area, app.dx_hunter_scroll, is_active, dx_list.len());
    let mut rows: Vec<Row> = dx_list[range.clone()]
        .iter()
        .map(|station| {
            #[cfg(test)]
            FORMATTED_ROWS.with(|count| count.set(count.get() + 1));
            create_dx_row(station, app, &columns, now)
        })
        .collect();

    // If no DX stations, show placeholder
    if dx_list.is_empty() {
        rows.push(Row::new(columns.iter().map(|c| {
            let text = match c {
                DxHunterColumn::Call => "No DX",
                DxHunterColumn::Entity => "stations",
                _ => "",
            };
            Cell::from(text).style(app.theme.muted)
        })));
    }

    let widths: Vec<Constraint> = columns.iter().map(|c| c.width()).collect();

    let table = Table::new(rows, widths)
        .header(header)
        .block(block)
        .column_spacing(1)
        .style(app.theme.text)
        // Visible cursor: reversed video + a leading marker on the
        // selected row so the operator can see exactly which station
        // Space will call.
        .row_highlight_style(
            Style::default()
                .add_modifier(Modifier::REVERSED)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol(HIGHLIGHT_SYMBOL);

    let mut table_state = TableState::default();
    if is_active && !range.is_empty() {
        let sel = app.dx_hunter_scroll.min(dx_list.len().saturating_sub(1));
        table_state.select(Some(sel - range.start));
    }

    f.render_stateful_widget(table, area, &mut table_state);

    // Show scroll indicator if there are more stations
    if dx_list.len() > (area.height as usize).saturating_sub(4) {
        let scroll_info = format!("{}/{}", app.dx_hunter_scroll + 1, dx_list.len());

        let scroll_area = Rect {
            x: area.x + area.width.saturating_sub(scroll_info.len() as u16 + 2),
            y: area.y,
            width: scroll_info.len() as u16 + 1,
            height: 1,
        };

        // On the top border: take the focus band's colours when it paints one.
        let scroll_style = if is_active && app.theme.focus.bg.is_some() {
            app.theme.focus
        } else {
            app.theme.muted
        };
        let scroll_text = ratatui::text::Line::from(Span::styled(scroll_info, scroll_style));

        let scroll_widget = ratatui::widgets::Paragraph::new(scroll_text);
        f.render_widget(scroll_widget, scroll_area);
    }

    Ok(())
}

/// The Entity cell: cqdx's authoritative name first, the offline entity the
/// row resolved at creation second, `"---"` when neither exists — with the
/// station's US state/territory appended when known (PAN-85). Runs no
/// entity lookup: this is called per row per frame (PAN-284).
fn entity_cell_text(station: &DxStation, state: Option<&str>) -> String {
    match station.display_entity() {
        Some(entity) => pancetta_core::dxcc::format_entity_with_state(entity, state),
        None => "---".to_string(),
    }
}

/// The Band cell: the band the row derived from its source's frequency
/// (PAN-345), or `"---"` when it is outside every band.
fn band_cell_text(station: &DxStation) -> String {
    station
        .band
        .map_or_else(|| "---".to_string(), |band| band.to_string())
}

/// Needed Grid and state tokens share the existing DXCC `+`/bold convention.
fn needed_span(
    value: String,
    needed: bool,
    normal: Style,
    stale: bool,
    app: &App,
) -> Span<'static> {
    if needed {
        Span::styled(
            format!("+{value}"),
            if stale {
                app.theme.muted.add_modifier(Modifier::BOLD)
            } else {
                needed_style(&app.theme)
            },
        )
    } else {
        Span::styled(value, normal)
    }
}

fn create_dx_row<'a>(
    station: &'a DxStation,
    app: &App,
    columns: &[DxHunterColumn],
    now: UtcTimestamp,
) -> Row<'a> {
    // Cross-panel global focus (Task 2): when some OTHER panel is active and
    // this row's callsign is the operator's current focus, flag it here too
    // — but only when DX Hunter itself is NOT the active panel, so we never
    // double up with the active panel's REVERSED row-highlight.
    let is_active_panel = matches!(app.active_panel, ActivePanel::DxHunter);
    let is_globally_focused = !is_active_panel && app.is_focused(&station.call_sign);

    // Tier-2 highlight (Task 3): one of our current active-QSO partners.
    let is_engaged = app.is_engaged(&station.call_sign);

    // Source indicator
    let src_str = station.source.to_string();
    let src_style = match station.source {
        SpotSource::Local => app.theme.success,
        SpotSource::Network | SpotSource::Both => app.theme.info,
        SpotSource::External | SpotSource::ExternalNetwork => app.theme.external,
    };

    // Callsign with need/notable markers. `!` = ATNO (all-time new one),
    // `+` = needed DXCC (not ATNO), `★` = notable. Markers stack so an
    // ATNO that's also notable reads "!★CALL". `▲` = band_needed (never
    // worked this entity on THIS band before, per the local QSO database —
    // a signal independent of `atno`/`needed`, which reflect cqdx's needed
    // set for the operator's currently-tuned band, not necessarily this
    // row's own band). Suppressed when `atno` is already set, since ATNO
    // (never worked on ANY band) already implies band-needed and a second
    // marker would be redundant noise. 2026-07-18, DX Hunter
    // per-band-needed gap.
    // ATNO comes from the displayed score (PAN-399), because a spot merge
    // overwrites the stored flag with cqdx's verdict.
    let (needed, atno) =
        app.dx_need_flags_shown(&station.call_sign, station.needed, station.ranked_atno());
    // PAN-575: the LoTW verdict is looked up after row selection and
    // filtering, for every source (local, network spot, external).
    let lotw_marked = app.lotw_marked(&station.call_sign);
    let call_display = format_call_display(station, atno, needed, is_engaged, lotw_marked);

    // Staleness check for network-only spots
    let is_stale = if !matches!(station.source, SpotSource::Local | SpotSource::External) {
        station
            .last_seen_network
            .map(|ts| {
                let age = now.as_second() - ts;
                age > 600 // >10 minutes
            })
            .unwrap_or(false)
    } else {
        false
    };

    let call_style = if is_stale {
        app.theme.muted
    } else if is_globally_focused {
        app.theme.focus.add_modifier(Modifier::BOLD)
    } else if atno {
        // ATNO — the highest-value catch. Bold + underline so it stands
        // apart from merely-notable (bold) rows.
        atno_style(&app.theme)
    } else if station.is_notable {
        app.theme.notable.add_modifier(Modifier::BOLD)
    } else if station.worked_before {
        app.theme.worked
    } else if needed {
        // Needed DXCC (band-fill, not ATNO).
        needed_style(&app.theme)
    } else if is_rare_dx_from_tier(station) {
        app.theme.needed.add_modifier(Modifier::BOLD)
    } else if station.distance.unwrap_or(0.0) > 5000.0 {
        app.theme.emphasis.add_modifier(Modifier::BOLD)
    } else {
        app.theme.callable.add_modifier(Modifier::BOLD)
    };
    // Tier-2 (engaged) highlight stacks on top of whatever the above chose —
    // the engaged token + underline, without discarding e.g. the tier-1 BOLD.
    // A filled focus (HighContrast) keeps its pair (`Theme::engaged_call`).
    let call_style = if is_engaged {
        app.theme
            .engaged_call(call_style, is_globally_focused && !is_stale)
    } else {
        call_style
    };

    let need = app.dx_need_for(&station.call_sign);
    // A pure network spot with no reported SNR stores snr:0, which is
    // indistinguishable from a real 0 dB. Render it as "---" so the operator
    // doesn't read a missing value as a strong-but-zero signal. Local decodes
    // (and Both) always carry a real measured SNR.
    let snr_str = format_dx_snr(&station.source, station.snr, station.best_snr_network);
    let rarity_str = crate::presentation::rarity_label(station.rarity_tier.as_deref());
    let rpt_str = station
        .reporter_count
        .map(|r| r.to_string())
        .unwrap_or_default();
    let last_str = format_time_ago(station.last_seen);
    let pri_str = format!("{}", station.priority_score);
    let band_str = band_cell_text(station);

    let dim = if is_stale {
        app.theme.muted
    } else {
        app.theme.text
    };

    let grid_span = match station
        .grid_square
        .as_deref()
        .and_then(crate::dx_need::canonical_grid_square)
    {
        Some(square) => needed_span(
            square,
            need.is_some_and(|n| n.grid_needed == Some(true)),
            dim,
            is_stale,
            app,
        ),
        None => Span::styled("---", dim),
    };
    let entity = entity_cell_text(station, None);
    let state = need
        .and_then(|n| n.state.as_deref())
        .or_else(|| app.station_state_for(&station.call_sign))
        .filter(|_| pancetta_core::dxcc::is_us_related_entity(&entity))
        .and_then(pancetta_core::dxcc::normalize_us_state);
    let entity_style = app.theme.info;
    let mut entity_spans = vec![Span::styled(entity, entity_style)];
    if let Some(code) = state {
        entity_spans.push(Span::styled(" - ", entity_style));
        entity_spans.push(needed_span(
            code.to_string(),
            need.is_some_and(|n| n.state_needed == Some(true)),
            entity_style,
            is_stale,
            app,
        ));
    }

    let rarity_style = match station.rarity_tier.as_deref() {
        Some("legendary") => app.theme.notable.add_modifier(Modifier::BOLD),
        Some("very_rare") => app.theme.needed.add_modifier(Modifier::BOLD),
        Some("rare") => app.theme.emphasis,
        _ => dim,
    };

    let snr_style = app.theme.snr(station.snr);

    let priority_style = match station.priority_score {
        score
            if score
                >= pancetta_qso::priority::PriorityTier::SpecialStation as u32
                    * pancetta_qso::priority::TIER_BAND_WIDTH =>
        {
            app.theme.needed.add_modifier(Modifier::BOLD)
        }
        score
            if score
                >= pancetta_qso::priority::PriorityTier::PerBandGridNew as u32
                    * pancetta_qso::priority::TIER_BAND_WIDTH =>
        {
            app.theme.emphasis.add_modifier(Modifier::BOLD)
        }
        _ => dim,
    };

    let why = if columns.contains(&DxHunterColumn::Why) {
        let reason = crate::dx_reason::reason_for(station, need, now);
        let spans = reason
            .compact()
            .split("; ")
            .enumerate()
            .flat_map(|(index, clause)| {
                let style = if !is_stale && index > 0 && index <= reason.cautions.len() {
                    app.theme.warning
                } else {
                    dim
                };
                let mut spans = Vec::new();
                if index > 0 {
                    spans.push(Span::styled("; ", dim));
                }
                spans.push(Span::styled(clause.to_owned(), style));
                spans
            })
            .collect::<Vec<_>>();
        Cell::from(Line::from(spans))
    } else {
        Cell::default()
    };

    // One cell per visible column (PAN-88), mirroring
    // `band_activity::create_message_row`.
    Row::new(
        [
            (DxHunterColumn::Src, Cell::from(src_str).style(src_style)),
            (
                DxHunterColumn::Call,
                Cell::from(call_display).style(call_style),
            ),
            (DxHunterColumn::Band, Cell::from(band_str).style(dim)),
            (DxHunterColumn::Entity, Cell::from(Line::from(entity_spans))),
            (DxHunterColumn::Grid, Cell::from(Line::from(grid_span))),
            (DxHunterColumn::Snr, Cell::from(snr_str).style(snr_style)),
            (
                DxHunterColumn::Rarity,
                Cell::from(rarity_str).style(rarity_style),
            ),
            (DxHunterColumn::Rpt, Cell::from(rpt_str).style(dim)),
            (DxHunterColumn::Last, Cell::from(last_str).style(dim)),
            (
                DxHunterColumn::Pri,
                Cell::from(pri_str).style(priority_style),
            ),
            (DxHunterColumn::Why, why),
        ]
        .into_iter()
        .filter(|(col, _)| columns.contains(col))
        .map(|(_, cell)| cell),
    )
}

/// Build the full callsign cell display: need/notable markers, band-needed
/// triangle, DX-watchlist diamond (#197), engaged dot, then the callsign,
/// and finally the PAN-575 LoTW suffix when it fits. Factored out of
/// `create_dx_row` so the glyph logic is unit-testable without a full
/// ratatui `Row`.
fn format_call_display(
    station: &DxStation,
    atno: bool,
    needed: bool,
    is_engaged: bool,
    lotw_marked: bool,
) -> String {
    let cell = format!(
        "{}{}{}{}{}",
        need_marker(atno, needed, station.is_notable),
        band_marker(station.band_needed, atno),
        if station.pinned {
            "◆"
        } else if station.watchlisted {
            "◇"
        } else {
            ""
        },
        if is_engaged { "● " } else { "" },
        station.call_sign
    );
    format!("{cell}{}", lotw_suffix(&cell, lotw_marked))
}

/// Check if a station is rare DX using cqdx.io rarity tier (preferred)
/// or fallback hardcoded prefix list.
fn is_rare_dx_from_tier(station: &DxStation) -> bool {
    match station.rarity_tier.as_deref() {
        Some("legendary") | Some("very_rare") => true,
        Some(_) => false,
        None => is_rare_dx_fallback(&station.call_sign),
    }
}

/// Fallback rare DX check when cqdx.io data is unavailable.
fn is_rare_dx_fallback(call_sign: &str) -> bool {
    let rare_prefixes = [
        "1A", "3Y", "4U", "7O", "8Q", "9Q", "BS7", "BV9", "BY9", "CY0", "CY9", "E3", "E4", "EK0",
        "FT/G", "FT/J", "FT/W", "FT/X", "FT/Z", "H40", "HK0", "P5", "S0", "T31", "T32", "T33",
        "VK0H", "VK0M", "VK9C", "VK9L", "VK9M", "VK9N", "VK9W", "VK9X", "VP8G", "VP8H", "VP8O",
        "VP8S", "XF4", "XU", "XW", "XX9", "YJ0", "Z2", "ZS8",
    ];
    rare_prefixes
        .iter()
        .any(|&prefix| call_sign.starts_with(prefix))
}

/// Check if a callsign is from a new DXCC entity
pub fn is_new_dxcc(call_sign: &str, worked_dxcc: &std::collections::HashSet<String>) -> bool {
    let dxcc_prefix = extract_dxcc_prefix(call_sign);
    !worked_dxcc.contains(&dxcc_prefix)
}

/// Extract DXCC prefix from callsign
fn extract_dxcc_prefix(call_sign: &str) -> String {
    // Very basic DXCC prefix extraction
    // In a real implementation, you'd use a proper DXCC database

    let call_upper = call_sign.to_uppercase();

    // Handle special cases with slashes
    if call_upper.contains('/') {
        let parts: Vec<&str> = call_upper.split('/').collect();

        // Portable operations: take the base call
        if parts.len() == 2 {
            if parts[1].len() <= 3 && parts[1].chars().all(|c| c.is_ascii_alphanumeric()) {
                // Likely a portable suffix like /P, /M, /MM
                return extract_base_prefix(parts[0]);
            } else if parts[0].len() <= 3 && parts[0].chars().all(|c| c.is_ascii_alphanumeric()) {
                // Likely a prefix like VK9/
                return parts[0].to_string();
            }
        }
    }

    extract_base_prefix(&call_upper)
}

fn extract_base_prefix(call_sign: &str) -> String {
    // Find the first digit
    if let Some(digit_pos) = call_sign.chars().position(|c| c.is_ascii_digit()) {
        if digit_pos == 0 {
            return call_sign.chars().take(2).collect();
        }

        // Standard format: prefix + digit + suffix
        let prefix_chars: String = call_sign.chars().take(digit_pos + 1).collect();
        return prefix_chars;
    }

    // Fallback: take first 2-3 characters
    call_sign.chars().take(3).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme;
    use std::collections::HashSet;

    struct Need(crate::dx_need::DxNeedStatus);
    impl crate::dx_need::DxNeedLookup for Need {
        fn lookup_need(
            &self,
            _: &str,
            _: Option<&'static str>,
            _: Option<&str>,
            _: Option<&str>,
            _: f64,
            _mode: Option<&str>,
        ) -> crate::dx_need::DxNeedStatus {
            self.0.clone()
        }
    }

    fn refresh_need(app: &mut App, needed: Option<bool>) {
        app.refresh_dx_need(Some(&Need(crate::dx_need::DxNeedStatus {
            grid_needed: needed,
            state: Some("AR".into()),
            state_needed: needed,
            ..Default::default()
        })));
    }

    fn render_buffer(app: &App, width: u16, height: u16) -> ratatui::buffer::Buffer {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|f| render_dx_hunter(f, f.area(), app).unwrap())
            .unwrap();
        terminal.backend().buffer().clone()
    }

    fn text(buf: &ratatui::buffer::Buffer) -> String {
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn cell_at_text<'a>(
        buf: &'a ratatui::buffer::Buffer,
        needle: &str,
    ) -> &'a ratatui::buffer::Cell {
        for y in 0..buf.area.height {
            let row: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
            if let Some(byte) = row.find(needle) {
                let x = row[..byte].chars().count() as u16;
                return &buf[(x, y)];
            }
        }
        panic!("missing {needle:?} in {}", text(buf));
    }

    /// Column (in cells) where `needle` starts on row `y`, if present.
    fn x_of(buf: &ratatui::buffer::Buffer, y: u16, needle: &str) -> Option<u16> {
        let row: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
        row.find(needle)
            .map(|byte| row[..byte].chars().count() as u16)
    }

    /// First row holding `needle`.
    fn y_of(buf: &ratatui::buffer::Buffer, needle: &str) -> Option<u16> {
        (0..buf.area.height).find(|&y| x_of(buf, y, needle).is_some())
    }

    /// The `len` cells of row `y` from column `x`, trimmed.
    fn cells(buf: &ratatui::buffer::Buffer, y: u16, x: u16, len: u16) -> String {
        (x..(x + len).min(buf.area.width))
            .map(|x| buf[(x, y)].symbol())
            .collect::<String>()
            .trim()
            .to_string()
    }

    /// The text under the "Band" heading on the row holding `call`.
    fn band_cell(buf: &ratatui::buffer::Buffer, call: &str) -> String {
        let header_y = y_of(buf, "Call").expect("header row");
        let band_x = x_of(buf, header_y, "Band").expect("Band heading");
        let y = y_of(buf, call).unwrap_or_else(|| panic!("row {call}: {}", text(buf)));
        cells(buf, y, band_x, 5)
    }

    fn cluster_app_station(app: &mut App, call: &str, hz: f64, band: Option<pancetta_core::Band>) {
        app.add_dx_spot(
            call.into(),
            hz,
            band,
            "FT8".into(),
            0,
            false,
            false,
            false,
            false,
        );
    }

    #[tokio::test]
    async fn cluster_row_shows_20m() {
        // PAN-345: a 14074.0 kHz cluster spot's row reads 20m under Band at
        // every canonical panel width, including the 32-cell Operate panel.
        let mut app = App::new(crate::Config::default(), None).await.unwrap();
        app.show_network_spots = true;
        cluster_app_station(
            &mut app,
            "JA1XYZ",
            14_074_000.0,
            Some(pancetta_core::Band::Band20m),
        );
        for width in [32, 40, 48, 53, 66, 80, 91, 97, 120] {
            let buf = render_buffer(&app, width, 8);
            crate::presentation::assert_readable_buffer(&buf);
            assert_eq!(
                band_cell(&buf, "JA1XYZ"),
                "20m",
                "width {width}: {}",
                text(&buf)
            );
        }
    }

    #[tokio::test]
    async fn band_column_adapts_without_clipping() {
        use pancetta_core::Band;
        let mut app = App::new(crate::Config::default(), None).await.unwrap();
        app.show_network_spots = true;
        let rows = [
            ("JA1AAA", 14_074_000.0, Some(Band::Band20m), "20m"),
            ("W1BBB", 1_840_000.0, Some(Band::Band160m), "160m"),
            ("VK2CCC", 432_174_000.0, Some(Band::Band70cm), "70cm"),
            ("ZL3DDD", 1_000_000.0, None, "---"),
        ];
        for (call, hz, band, _) in rows {
            cluster_app_station(&mut app, call, hz, band);
        }
        for selected in [false, true] {
            app.active_panel = if selected {
                ActivePanel::DxHunter
            } else {
                ActivePanel::BandActivity
            };
            for (w, h) in [(0, 0), (1, 1), (2, 2), (4, 3)] {
                render_buffer(&app, w, h);
            }
            for width in 16..=200u16 {
                let buf = render_buffer(&app, width, 10);
                crate::presentation::assert_readable_buffer(&buf);
                let header_y = y_of(&buf, "Call").expect("header row");
                if visible_columns(width).contains(&DxHunterColumn::Band) {
                    assert!(x_of(&buf, header_y, "Band").is_some(), "width {width}");
                    for (call, _, _, shown) in rows {
                        assert_eq!(
                            band_cell(&buf, call),
                            shown,
                            "width {width} {call}: {}",
                            text(&buf)
                        );
                    }
                } else {
                    assert!(x_of(&buf, header_y, "Band").is_none(), "width {width}");
                    assert!(x_of(&buf, header_y, "Ban").is_none(), "no stub heading");
                }
            }
        }
    }

    #[tokio::test]
    async fn band_column_empty_unknown_and_stale_states() {
        // Empty: the existing placeholder, with a blank Band cell.
        let mut app = App::new(crate::Config::default(), None).await.unwrap();
        app.show_network_spots = true;
        let buf = render_buffer(&app, 32, 8);
        let output = text(&buf);
        assert!(
            output.contains("No DX") && output.contains("stations"),
            "{output}"
        );
        assert_eq!(band_cell(&buf, "No DX"), "", "{output}");

        // Unknown band reads "---".
        cluster_app_station(&mut app, "ZL3DDD", 1_000_000.0, None);
        let buf = render_buffer(&app, 40, 8);
        assert_eq!(band_cell(&buf, "ZL3DDD"), "---");

        // Stale network rows dim the Band cell; a selected row is reversed.
        let mut row = make_test_station("JA1STL");
        row.band = Some(pancetta_core::Band::Band20m);
        row.source = SpotSource::Network;
        row.last_seen_network = Some(UtcTimestamp::now().as_second() - 601);
        app.dx_stations.clear();
        app.dx_stations.insert(row.call_sign.clone(), row);
        for selected in [false, true] {
            app.active_panel = if selected {
                ActivePanel::DxHunter
            } else {
                ActivePanel::BandActivity
            };
            let buf = render_buffer(&app, 40, 8);
            crate::presentation::assert_readable_buffer(&buf);
            assert_eq!(band_cell(&buf, "JA1STL"), "20m");
            let header_y = y_of(&buf, "Call").unwrap();
            let band_x = x_of(&buf, header_y, "Band").unwrap();
            let y = y_of(&buf, "JA1STL").unwrap();
            let cell = &buf[(band_x, y)];
            assert_eq!(cell.fg, theme::fg_color(app.theme.muted));
            assert_eq!(cell.modifier.contains(Modifier::REVERSED), selected);
        }
    }

    async fn needed_app() -> App {
        let mut app = App::new(crate::Config::default(), None).await.unwrap();
        app.show_network_spots = true;
        let mut station = make_test_station("W5ABC");
        station.grid_square = Some("em34ab".into());
        station.needed = true;
        app.dx_stations.insert(station.call_sign.clone(), station);
        app.set_station_state("W5ABC", "AR");
        refresh_need(&mut app, Some(true));
        app
    }

    #[tokio::test]
    async fn pan353_rendered_text_rarity_labels() {
        let mut app = needed_app().await;
        for (slug, label) in [
            (Some("legendary"), "Legendary"),
            (Some("very_rare"), "Very rare"),
            (Some("rare"), "Rare"),
            (Some("uncommon"), "Uncommon"),
            (Some("common"), "Common"),
            (Some("future_tier"), "Unknown"),
            (None, "-"),
        ] {
            app.dx_stations.get_mut("W5ABC").unwrap().rarity_tier = slug.map(str::to_owned);
            for selected in [false, true] {
                app.active_panel = if selected {
                    ActivePanel::DxHunter
                } else {
                    ActivePanel::BandActivity
                };
                for width in [100, 120] {
                    let buf = render_buffer(&app, width, 8);
                    crate::presentation::assert_readable_buffer(&buf);
                    assert!(text(&buf).contains(label), "{label}: {}", text(&buf));
                    if slug == Some("very_rare") {
                        assert_eq!(
                            cell_at_text(&buf, label).fg,
                            theme::fg_color(app.theme.needed)
                        );
                    }
                    assert!(!text(&buf).contains("very_rare"));
                }
            }
        }
    }
    #[tokio::test]
    async fn needed_grid_and_state_render_glyphs_and_only_their_own_highlight() {
        let mut app = needed_app().await;
        let buf = render_buffer(&app, 106, 8);
        assert!(text(&buf).contains("United States - +AR"));
        assert!(
            text(&buf).contains("+W5ABC"),
            "existing call marker remains"
        );
        for token in ["+EM34", "+AR"] {
            let cell = cell_at_text(&buf, token);
            assert_eq!(cell.fg, theme::fg_color(app.theme.needed));
            assert!(cell.modifier.contains(Modifier::BOLD));
        }
        let entity = cell_at_text(&buf, "United States");
        assert_eq!(entity.fg, theme::fg_color(app.theme.info));
        assert!(!entity.modifier.contains(Modifier::BOLD));
        assert_eq!(
            app.dx_stations["W5ABC"].grid_square.as_deref(),
            Some("em34ab")
        );
        refresh_need(&mut app, Some(false));
        let buf = render_buffer(&app, 106, 8);
        assert!(text(&buf).contains("United States - AR"));
        assert!(!text(&buf).contains("+AR"));
        assert!(!text(&buf).contains("+EM34"));
        assert!(text(&buf).contains("+W5ABC"));
        let grid = cell_at_text(&buf, "EM34");
        assert_eq!(grid.fg, theme::fg_color(app.theme.text));
        assert!(!grid.modifier.contains(Modifier::BOLD));
        assert_eq!(cell_at_text(&buf, "AR").fg, theme::fg_color(app.theme.info));
    }

    #[tokio::test]
    async fn stale_and_selected_need_markers_remain_legible() {
        let mut app = needed_app().await;
        let station = app.dx_stations.get_mut("W5ABC").unwrap();
        station.source = SpotSource::Network;
        station.last_seen_network = Some(UtcTimestamp::now().as_second() - 601);
        for selected in [false, true] {
            app.active_panel = if selected {
                ActivePanel::DxHunter
            } else {
                ActivePanel::BandActivity
            };
            let buf = render_buffer(&app, 108, 8);
            for token in ["+EM34", "+AR"] {
                let cell = cell_at_text(&buf, token);
                assert_eq!(cell.fg, theme::fg_color(app.theme.muted));
                assert!(cell.modifier.contains(Modifier::BOLD));
                assert_eq!(cell.modifier.contains(Modifier::REVERSED), selected);
            }
        }
    }

    #[tokio::test]
    async fn unknown_history_and_no_provider_render_plain_known_values() {
        let mut app = needed_app().await;
        for history in [None, Some(false)] {
            refresh_need(&mut app, history);
            let buf = render_buffer(&app, 106, 8);
            assert!(text(&buf).contains("United States - AR"));
            assert!(!text(&buf).contains("+EM34"));
            assert!(!text(&buf).contains("+AR"));
        }
        app.refresh_dx_need(None);
        let buf = render_buffer(&app, 106, 8);
        assert!(text(&buf).contains("United States - AR"));
        assert!(!text(&buf).contains("+EM34"));
    }

    #[tokio::test]
    async fn render_validates_grid_and_state_and_preserves_entity_precedence() {
        let mut app = needed_app().await;
        for (call, entity, state, expected) in [
            ("JA1ABC", None, Some("AR"), "Japan"),
            ("KH6ABC", None, Some("HI"), "Hawaii - +HI"),
            ("<W5ABC>", None, Some("ar"), "United States - +AR"),
            ("W5ABC", Some("Japan"), Some("AR"), "Japan"),
            ("W5ABC", None, Some("XX"), "United States"),
            ("W5ABC", None, None, "United States"),
            ("<...>", None, Some("AR"), "---"),
        ] {
            app.dx_stations.clear();
            app.dx_states.clear();
            let mut row = make_test_station(call);
            row.entity_name = entity.map(str::to_string);
            row.grid_square = Some("EM3é".into());
            app.dx_stations.insert(call.into(), row);
            app.refresh_dx_need(Some(&Need(crate::dx_need::DxNeedStatus {
                grid_needed: Some(true),
                state: state.map(str::to_string),
                state_needed: Some(true),
                ..Default::default()
            })));
            let buf = render_buffer(&app, 106, 8);
            let output = text(&buf);
            assert!(output.contains(expected), "{call}: {output}");
            assert!(!output.contains("+EM"));
            assert!(!output.contains("EM3é"));
            if !expected.contains(" - ") {
                assert!(!output.contains(" - +"), "{output}");
            }
        }
    }

    #[tokio::test]
    async fn five_cell_grid_is_whole_or_absent_and_empty_tiny_panels_do_not_panic() {
        assert_eq!(visible_columns(72), DxHunterColumn::ALL[..10]);
        assert_ne!(visible_columns(71), DxHunterColumn::ALL[..10]);
        assert!(!visible_columns(62).contains(&DxHunterColumn::Grid));
        assert!(visible_columns(63).contains(&DxHunterColumn::Grid));
        let mut app = needed_app().await;
        app.active_panel = ActivePanel::DxHunter;
        for width in 16..=110 {
            let buf = render_buffer(&app, width, 8);
            let output = text(&buf);
            if visible_columns(width).contains(&DxHunterColumn::Grid) {
                assert!(output.contains("+EM34"), "width {width}: {output}");
                assert!(output.contains("Grid"));
            } else {
                assert!(!output.contains("+EM"), "width {width}: {output}");
            }
        }
        app.dx_stations.clear();
        let buf = render_buffer(&app, 100, 8);
        assert!(text(&buf).contains("No DX"));
        assert!(text(&buf).contains("stations"));
        for (w, h) in [(0, 0), (1, 1), (2, 2), (4, 3)] {
            render_buffer(&app, w, h);
        }
    }

    // ---- PAN-88: adaptive columns ----
    // Canonical panel widths: Operate's 40% right column at 80/100/120/132
    // columns, then the wide tier (160 columns, and Hunt view at 80).

    #[tokio::test]
    async fn why_cell_shows_compact_reason_and_portable_hedge() {
        let mut app = super::super::station_card::tests::ranked_app("W5XYZ/P", false, false).await;
        let buf = render_buffer(&app, 132, 8);
        assert!(text(&buf).contains("maybe POTA/SOTA"), "{}", text(&buf));
        let other = super::super::station_card::tests::ranked_app("JA1ABC", true, false).await;
        app.dx_stations.extend(other.dx_stations);
        let buf = render_buffer(&app, 132, 8);
        assert!(text(&buf).contains("new entity on 20M"));
    }

    #[tokio::test]
    async fn why_cell_is_muted_on_stale_rows() {
        let mut app = super::super::station_card::tests::ranked_app("W5XYZ/P", false, true).await;
        let station = app.dx_stations.get_mut("W5XYZ/P").unwrap();
        station.source = SpotSource::Both;
        station.last_seen_network = Some(UtcTimestamp::now().as_second() - 601);
        let buf = render_buffer(&app, 200, 8);
        for text in [
            "no award need",
            "QSO failed this session",
            "maybe POTA/SOTA",
        ] {
            assert_eq!(
                cell_at_text(&buf, text).fg,
                theme::fg_color(app.theme.muted)
            );
        }
    }

    #[test]
    fn why_column_joins_last_at_width_97() {
        // PAN-345: the five-cell Band column (plus its spacing) moved every
        // later column's threshold six cells wider.
        assert!(!visible_columns(96).contains(&DxHunterColumn::Why));
        assert_eq!(visible_columns(97).last(), Some(&DxHunterColumn::Why));
    }

    #[test]
    fn visible_columns_compact_tier_at_operate_80() {
        use DxHunterColumn::*;
        assert_eq!(visible_columns(32), vec![Call, Band, Entity]);
    }

    #[test]
    fn visible_columns_at_operate_100() {
        use DxHunterColumn::*;
        assert_eq!(visible_columns(40), vec![Call, Band, Entity, Snr]);
    }

    #[test]
    fn visible_columns_at_operate_120() {
        use DxHunterColumn::*;
        assert_eq!(
            visible_columns(48),
            vec![Call, Band, Entity, Snr, Last, Pri]
        );
    }

    #[test]
    fn visible_columns_at_operate_132() {
        use DxHunterColumn::*;
        assert_eq!(
            visible_columns(53),
            vec![Call, Band, Entity, Snr, Last, Pri]
        );
    }

    #[test]
    fn visible_columns_wide_tier_shows_all() {
        use DxHunterColumn::*;
        assert_eq!(
            visible_columns(66),
            vec![Call, Band, Entity, Grid, Snr, Rarity, Last, Pri]
        );
        assert_eq!(visible_columns(80), DxHunterColumn::ALL[..10]);
        assert_eq!(visible_columns(91), DxHunterColumn::ALL[..10]);
        assert_eq!(visible_columns(97), DxHunterColumn::ALL);
    }

    #[test]
    fn band_column_joins_right_after_call() {
        use DxHunterColumn::*;
        assert_eq!(visible_columns(21), vec![Call]);
        assert_eq!(visible_columns(22), vec![Call, Band]);
        assert_eq!(visible_columns(31), vec![Call, Band, Entity]);
    }

    #[test]
    fn visible_columns_are_in_display_order_and_monotonic() {
        for w in 16..=200u16 {
            let cols = visible_columns(w);
            let positions: Vec<usize> = cols
                .iter()
                .map(|c| DxHunterColumn::ALL.iter().position(|a| a == c).unwrap())
                .collect();
            assert!(
                positions.windows(2).all(|p| p[0] < p[1]),
                "width {w}: {cols:?} not in display order"
            );
            let wider = visible_columns(w + 1);
            assert!(
                cols.iter().all(|c| wider.contains(c)),
                "width {w}: {cols:?} not a subset of {wider:?}"
            );
        }
    }

    #[test]
    fn visible_columns_always_fit_their_budget() {
        for w in 16..=200u16 {
            let cols = visible_columns(w);
            let used: u16 = cols.iter().map(|c| c.min_width()).sum::<u16>() + cols.len() as u16 - 1;
            assert!(used <= w - 4, "width {w}: {cols:?} needs {used}");
        }
    }

    #[test]
    fn every_header_is_at_least_as_narrow_as_its_column() {
        for c in DxHunterColumn::ALL {
            assert!(c.header().len() as u16 <= c.min_width(), "{c:?}");
        }
    }

    #[test]
    fn priority_style_thresholds_track_tier_band_width() {
        assert_eq!(
            pancetta_qso::priority::PriorityTier::SpecialStation as u32
                * pancetta_qso::priority::TIER_BAND_WIDTH,
            3000
        );
        assert_eq!(
            pancetta_qso::priority::PriorityTier::PerBandGridNew as u32
                * pancetta_qso::priority::TIER_BAND_WIDTH,
            2000
        );
    }

    #[test]
    fn test_is_rare_dx_fallback() {
        assert!(is_rare_dx_fallback("3Y0X"));
        assert!(is_rare_dx_fallback("VP8STI"));
        assert!(!is_rare_dx_fallback("W1ABC"));
        assert!(!is_rare_dx_fallback("G0XYZ"));
    }

    #[test]
    fn test_extract_dxcc_prefix() {
        assert_eq!(extract_dxcc_prefix("W1ABC"), "W1");
        assert_eq!(extract_dxcc_prefix("G0XYZ"), "G0");
        assert_eq!(extract_dxcc_prefix("JA1ABC"), "JA1");
        assert_eq!(extract_dxcc_prefix("VK9/W1ABC"), "VK9");
        assert_eq!(extract_dxcc_prefix("W1ABC/P"), "W1");
    }

    #[test]
    fn test_is_new_dxcc() {
        let mut worked = HashSet::new();
        worked.insert("W1".to_string());
        worked.insert("G0".to_string());

        assert!(is_new_dxcc("JA1ABC", &worked));
        assert!(!is_new_dxcc("W1XYZ", &worked));
    }

    #[test]
    fn network_spot_without_snr_renders_dashes() {
        // Pure network spot, no reported SNR -> "---" (not "+0").
        assert_eq!(
            format_dx_snr(&SpotSource::Network, 0, None),
            "---",
            "network-no-SNR must show ---"
        );
        // Network spot WITH a real SNR renders it.
        assert_eq!(format_dx_snr(&SpotSource::Network, -7, Some(-7)), "-7");
        // A local 0 dB decode is a real measurement -> "+0", never "---".
        assert_eq!(format_dx_snr(&SpotSource::Local, 0, None), "+0");
        assert_eq!(format_dx_snr(&SpotSource::Both, 12, Some(12)), "+12");
    }

    #[tokio::test]
    async fn atno_marker_follows_the_displayed_score_after_a_spot_refresh() {
        let mut app = App::new(crate::Config::default(), None).await.unwrap();
        let view = crate::DecodedMessageView {
            timestamp: UtcTimestamp::now(),
            frequency: 14.074,
            mode: "FT8".to_string(),
            snr: -10,
            delta_time: 0.0,
            delta_freq: 1500.0,
            call_sign: Some("ZL1ABC".to_string()),
            grid_square: None,
            message: "CQ ZL1ABC".into(),
            distance: None,
            bearing: None,
            slot_parity: None,
            is_directed_at_us: false,
            worked_before: false,
            needed: true,
            atno: true,
            band_needed: true,
            priority_score: None,
            priority_factors: None,
            is_own_tx: false,
            external: false,
        };

        app.add_decoded_message(view).await.unwrap();
        let spot = crate::tui_runner::CqdxSpotInfo {
            dx_call: "ZL1ABC".to_string(),
            band: "20m".to_string(),
            mode: "FT8".to_string(),
            frequency_hz: 14_074_000,
            grid: Some("PM95".to_string()),
            rarity_tier: "rare".to_string(),
            reporter_count: 3,
            best_snr: Some(-10),
            confidence: 0.9,
            first_seen: UtcTimestamp::now().as_second(),
            last_seen: UtcTimestamp::now().as_second(),
            is_notable: false,
            notable_type: None,
            entity_name: "New Zealand".to_string(),
            needed: false,
            atno: false,
        };

        app.merge_spot_groups(&[spot]);
        app.refresh_dx_need(Some(&Need(crate::dx_need::DxNeedStatus {
            dxcc_needed: Some(true),
            dxcc_source: Some(pancetta_qso::priority::NeedSource::LocalLogbook),
            ..Default::default()
        })));
        // Keep cross-panel focus styling from overriding the ATNO colour.
        app.active_panel = ActivePanel::DxHunter;
        let buf = render_buffer(&app, 220, 12);
        let output = text(&buf);
        assert!(output.contains("!ZL1ABC"), "{output}");
        assert!(!output.contains("▲ZL1ABC"), "{output}");
        let cell = cell_at_text(&buf, "!ZL1ABC");
        assert_eq!(cell.fg, atno_style(&app.theme).fg.unwrap());
        assert!(cell.modifier.contains(atno_style(&app.theme).add_modifier));
    }

    #[tokio::test]
    async fn needed_marker_follows_this_frames_cqdx_verdict() {
        // PAN-93: a row stored before cqdx answered gains `+` once the list
        // loads, and loses `+`/`!` once the list says not needed, without
        // waiting for another decode. No verdict leaves the stored flags.
        let mut app = App::new(crate::Config::default(), None).await.unwrap();
        app.show_network_spots = true;
        // (needed, atno) stored at decode time, verdict, expected marker.
        for (needed, atno, verdict, marker) in [
            (false, false, Some(true), "+"),
            (true, false, Some(false), ""),
            (true, true, Some(false), ""),
            (true, true, Some(true), "!"),
            (true, false, None, "+"),
            (false, false, None, ""),
        ] {
            let mut station = make_test_station("JA1ABC");
            station.needed = needed;
            station.atno = atno;
            app.dx_stations.insert(station.call_sign.clone(), station);
            app.refresh_dx_need(Some(&Need(crate::dx_need::DxNeedStatus {
                dxcc_needed: verdict,
                ..Default::default()
            })));
            let output = text(&render_buffer(&app, 100, 8));
            let shown = ["!", "+"]
                .into_iter()
                .find(|m| output.contains(&format!("{m}JA1ABC")))
                .unwrap_or("");
            assert!(output.contains("JA1ABC"), "{output}");
            assert_eq!(
                shown, marker,
                "needed={needed} atno={atno} verdict={verdict:?}: {output}"
            );
        }
    }

    #[tokio::test]
    async fn entity_identity_correction_renders_existing_markers() {
        let mut app = App::new(crate::Config::default(), None).await.unwrap();
        app.show_network_spots = true;
        for (needed, atno, expected) in [
            (true, true, "!7K1ABC"),
            (true, false, "+7K1ABC"),
            (false, false, "7K1ABC"),
        ] {
            let mut japan = make_test_station("7K1ABC");
            japan.needed = needed;
            japan.atno = atno;
            assert_eq!(
                format_call_display(&japan, atno, needed, false, false),
                expected
            );
            app.dx_stations.insert(japan.call_sign.clone(), japan);
            let rendered = text(&render_buffer(&app, 120, 8));
            assert!(rendered.contains(expected), "{rendered}");
            assert!(rendered.contains("Japan"), "{rendered}");
            if !needed {
                assert!(!rendered.contains("!7K1ABC") && !rendered.contains("+7K1ABC"));
            }
        }
        let kg4 = make_test_station("KG4OJT");
        assert_eq!(entity_cell_text(&kg4, None), "United States");
        app.dx_stations.insert(kg4.call_sign.clone(), kg4);
        let rendered = text(&render_buffer(&app, 120, 8));
        assert!(rendered.contains("United States"), "{rendered}");
        assert!(!rendered.contains("Guantanamo"), "{rendered}");
    }

    #[test]
    fn need_marker_priority_and_stacking() {
        // Plain station — no marker.
        assert_eq!(need_marker(false, false, false), "");
        // Needed (non-ATNO) → '+'.
        assert_eq!(need_marker(false, true, false), "+");
        // ATNO → '!' and beats the '+' even if needed is also set.
        assert_eq!(need_marker(true, true, false), "!");
        // Notable stacks after the need marker.
        assert_eq!(need_marker(true, true, true), "!★");
        assert_eq!(need_marker(false, true, true), "+★");
        // Notable-only.
        assert_eq!(need_marker(false, false, true), "★");
    }

    #[test]
    fn watchlist_glyph_appears_when_watchlisted() {
        // Mirrors the band_needed precedent: the glyph is additive to the
        // need_marker cluster, not folded into need_marker itself (keeps
        // need_marker's existing signature/tests untouched).
        let mut station = make_test_station("JA1ABC");
        station.watchlisted = true;
        let call_display =
            format_call_display(&station, station.atno, station.needed, false, false);
        assert!(
            call_display.contains('◇'),
            "expected watchlist glyph in {call_display}"
        );
    }

    #[test]
    fn pinned_watchlist_glyph_takes_precedence() {
        let mut station = make_test_station("VP8PJ");
        station.watchlisted = true;
        station.pinned = true;
        let display = format_call_display(&station, false, false, false, false);
        assert!(display.contains('◆'));
        assert!(!display.contains('◇'));
    }

    #[test]
    fn watchlist_glyph_absent_when_not_watchlisted() {
        let station = make_test_station("W1XYZ");
        let call_display =
            format_call_display(&station, station.atno, station.needed, false, false);
        assert!(!call_display.contains('◇'));
    }

    // --- PAN-85: Entity cell state suffix ---

    #[test]
    fn entity_cell_appends_known_state_for_us_station() {
        let s = make_test_station("W5ABC"); // no entity_name -> offline resolver -> United States
        assert_eq!(entity_cell_text(&s, Some("AR")), "United States - AR");
    }

    #[test]
    fn entity_cell_without_state_is_entity_alone() {
        let s = make_test_station("W5ABC");
        assert_eq!(entity_cell_text(&s, None), "United States");
    }

    #[test]
    fn entity_cell_never_suffixes_a_non_us_entity() {
        let s = make_test_station("JA1ABC");
        assert_eq!(entity_cell_text(&s, Some("AR")), "Japan");
    }

    #[test]
    fn entity_cell_prefers_cqdx_entity_name_and_still_suffixes() {
        let mut s = make_test_station("W5ABC");
        s.entity_name = Some("United States".into());
        assert_eq!(entity_cell_text(&s, Some("ar")), "United States - AR");
    }

    #[test]
    fn entity_cell_unresolvable_stays_dashes() {
        let s = make_test_station("<...>");
        assert_eq!(entity_cell_text(&s, Some("AR")), "---");
    }

    /// PAN-284 scenario 3: every row carries its resolved entity, and a frame
    /// renders it without a lookup.
    #[tokio::test]
    async fn a_150_row_frame_shows_each_rows_carried_entity() {
        // Every W…ABC call resolves to "United States". If the renderer ran a
        // lookup, that name would appear instead of the carried sentinel.
        let mut app = App::new(crate::Config::default(), None).await.unwrap();
        app.show_network_spots = true;
        for i in 0..150 {
            let call = format!("W{i}ABC");
            let mut row = make_test_station(&call);
            row.offline_entity = Some("Sentinel");
            app.dx_stations.insert(call, row);
        }
        let rendered = text(&render_buffer(&app, 160, 60));
        assert!(rendered.contains("Sentinel"), "{rendered}");
        assert!(!rendered.contains("United States"), "{rendered}");
    }

    #[test]
    fn cqdx_entity_name_still_wins_over_the_carried_entity() {
        let mut s = make_test_station("JA1ABC");
        s.offline_entity = Some("Sentinel");
        s.entity_name = Some("Nippon (cqdx)".into());
        assert_eq!(entity_cell_text(&s, None), "Nippon (cqdx)");
    }

    async fn pan319_ranked_app(len: usize) -> App {
        let mut app = App::new(crate::Config::default(), None).await.unwrap();
        app.show_network_spots = true;
        app.active_panel = ActivePanel::DxHunter;
        app.active_view = crate::view::ActiveView::Hunt;
        for i in 0..len {
            let call = format!("W{i}ABC");
            let mut station = make_test_station(&call);
            station.priority_score = (len - i) as u32;
            app.dx_stations.insert(call, station);
        }
        app
    }

    #[tokio::test]
    async fn pan319_formats_only_visible_rows() {
        for len in [60, 150] {
            let mut app = pan319_ranked_app(len).await;
            for selected in [0, 40, len - 1] {
                app.dx_hunter_scroll = selected;
                FORMATTED_ROWS.with(|n| n.set(0));
                let buffer = render_buffer(&app, 132, 10);
                assert_eq!(FORMATTED_ROWS.with(|n| n.get()), 7);
                assert!(text(&buffer).contains(&app.displayed_dx_stations()[selected].call_sign));
            }
            FORMATTED_ROWS.with(|n| n.set(0));
            render_buffer(&app, 132, 2);
            assert_eq!(FORMATTED_ROWS.with(|n| n.get()), 0);
        }
    }

    #[tokio::test]
    async fn pan319_viewport_preserves_order_and_selection() {
        let mut app = pan319_ranked_app(60).await;
        for selected in [0, 40, 59] {
            app.dx_hunter_scroll = selected;
            let ordered = app.displayed_dx_stations();
            let range = viewport(Rect::new(0, 0, 132, 10), selected, true, ordered.len());
            let buffer = render_buffer(&app, 132, 10);
            let output = text(&buffer);
            let mut previous = 0;
            for station in &ordered[range.clone()] {
                let position = output.find(&station.call_sign).unwrap();
                assert!(position >= previous);
                previous = position;
            }
            let target = &ordered[selected].call_sign;
            assert!(cell_at_text(&buffer, target)
                .modifier
                .contains(Modifier::REVERSED));
            assert_eq!(app.get_selected_station().unwrap().0, *target);
            assert!(output.contains(&format!("{}/60", selected + 1)));
        }
        app.active_panel = ActivePanel::BandActivity;
        assert_eq!(viewport(Rect::new(0, 0, 132, 10), 40, false, 60), 0..7);
        let output = text(&render_buffer(&app, 132, 10));
        assert!(output.contains(&app.displayed_dx_stations()[0].call_sign));
    }

    #[tokio::test]
    async fn pan319_resize_keeps_selected_station_visible() {
        let mut app = pan319_ranked_app(60).await;
        app.dx_hunter_scroll = 40;
        app.clamp_dx_hunter_selection();
        let target = app.get_selected_station().unwrap().0;
        for (width, height) in [(132, 80), (132, 24), (0, 0), (1, 1), (132, 24)] {
            app.handle_resize(width, height).await.unwrap();
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|f| crate::ui::draw(f, &app).unwrap())
                .unwrap();
            if height >= 24 {
                let buffer = terminal.backend().buffer();
                assert!(
                    text(buffer).contains(&target),
                    "{width}x{height}: {}",
                    text(buffer)
                );
                assert!(cell_at_text(buffer, &target)
                    .modifier
                    .contains(Modifier::REVERSED));
            }
            assert_eq!(app.get_selected_station().unwrap().0, target);
        }
    }

    fn make_test_station(call: &str) -> crate::app::DxStation {
        crate::app::DxStation {
            call_sign: call.to_string(),
            grid_square: None,
            grid_origin: None,
            frequency: 14.074,
            band: None,
            mode: "FT8".to_string(),
            last_seen: UtcTimestamp::now(),
            snr: -10,
            distance: None,
            bearing: None,
            worked_before: false,
            needed: false,
            atno: false,
            band_needed: false,
            priority_score: 0,
            local_rank: None,
            network_rank: None,
            source: crate::app::SpotSource::Local,
            entity_name: None,
            offline_entity: pancetta_core::dxcc::entity_for_callsign(call),
            rarity_tier: None,
            reporter_count: None,
            is_notable: false,
            notable_type: None,
            confidence: None,
            best_snr_network: None,
            last_seen_network: None,
            audio_offset_hz: None,
            slot_parity: None,
            spot_rf_hz: None,
            watchlisted: false,
            pinned: false,
        }
    }
}

#[cfg(test)]
#[path = "dx_hunter/tests/external_source_tests.rs"]
mod external_source_tests;

#[cfg(test)]
#[path = "dx_hunter/tests/network_spot_band_tests.rs"]
mod network_spot_band_tests;
