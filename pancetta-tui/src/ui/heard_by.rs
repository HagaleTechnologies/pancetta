//! PAN-569: drawing for the heard-by model in [`crate::heard_by`]: the
//! `Shift+Y` overlay (who PSKReporter says heard our signal) here, and the
//! TX-strip summary in `ui::push_heard_by_summary`. Every string drawn comes
//! from `crate::heard_by`, every colour from the theme (I37). Display only
//! (I46): nothing drawn here feeds a TX decision.
use ratatui::{
    layout::Rect,
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
    Frame,
};

use crate::app::App;
use crate::heard_by::{self, HeardByView};

/// The overlay title.
pub const TITLE: &str = " Heard by — \u{2191}\u{2193} scroll, Esc/Y close ";

/// Rows of the list that fit in a box of `inner_height` rows, given the
/// status lines above it: status, blank, header, rows, footer.
fn visible_rows(inner_height: u16, status_lines: usize) -> usize {
    usize::from(inner_height).saturating_sub(status_lines + 3)
}

/// The largest scroll offset for the current view: the rows that do not fit.
pub fn max_scroll(app: &App, inner_height: u16) -> usize {
    let Some(snapshot) = app.heard_by.as_ref() else {
        return 0;
    };
    let now = crate::render_time::now();
    let dial_hz = crate::app::dial_hz_from_mhz(app.station_info.operating_frequency);
    let view = HeardByView::build(snapshot, dial_hz, now);
    let status = heard_by::status_line(Some(snapshot), view.band_name, now).len();
    view.rows_on_band
        .len()
        .saturating_sub(visible_rows(inner_height, status))
}

/// The modal box: the Recent QSOs geometry (76×20 at 80×24).
pub fn modal_area(area: Rect) -> Rect {
    let width = area.width.saturating_sub(4);
    let height = area
        .height
        .saturating_sub(if area.height < 12 { 0 } else { 4 });
    Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    }
}

/// Draw the heard-by overlay centred in `area`.
pub fn render_heard_by_overlay(f: &mut Frame<'_>, area: Rect, app: &App) {
    if area.width < 20 || area.height < 6 {
        return;
    }
    let modal = modal_area(area);
    f.render_widget(Clear, modal);
    let block = Block::default()
        .borders(Borders::ALL)
        .title(TITLE)
        .style(app.theme.modal)
        .border_style(app.theme.modal_border);
    let inner = block.inner(modal);
    f.render_widget(block, modal);

    let theme = &app.theme;
    let now = crate::render_time::now();
    let mut lines: Vec<Line<'static>> = Vec::new();

    let Some(snapshot) = app.heard_by.as_ref() else {
        for text in heard_by::status_line(None, None, now) {
            lines.push(Line::from(Span::styled(format!(" {text}"), theme.text)));
        }
        f.render_widget(Paragraph::new(lines).style(theme.modal), inner);
        return;
    };

    let dial_hz = crate::app::dial_hz_from_mhz(app.station_info.operating_frequency);
    let view = HeardByView::build(snapshot, dial_hz, now);
    let status = heard_by::status_line(Some(snapshot), view.band_name, now);
    let status_style = if snapshot.unavailable_since.is_some() {
        theme.warning
    } else {
        theme.text
    };
    // The leading pad stays on the modal surface, so a warning token with
    // its own background (Light) paints only the words.
    for text in &status {
        lines.push(Line::from(vec![
            Span::styled(" ", theme.text),
            Span::styled(text.clone(), status_style),
        ]));
    }
    if snapshot.last_good.is_some() {
        lines.push(Line::from(""));
        if view.rows_on_band.is_empty() {
            lines.push(Line::from(Span::styled(
                format!(" {}", heard_by::empty_line(view.band_name)),
                theme.text,
            )));
        } else {
            lines.push(Line::from(Span::styled(
                heard_by::header_line(),
                theme.heading,
            )));
            let fit = visible_rows(inner.height, status.len());
            let max = view.rows_on_band.len().saturating_sub(fit);
            let start = app.heard_by_scroll.min(max);
            for row in view.rows_on_band.iter().skip(start).take(fit) {
                lines.push(Line::from(Span::styled(
                    heard_by::row_line(row, now),
                    theme.text,
                )));
            }
        }
    }
    f.render_widget(Paragraph::new(lines).style(theme.modal), inner);

    if inner.height > 0 {
        let footer = Rect {
            y: inner.y + inner.height - 1,
            height: 1,
            ..inner
        };
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                heard_by::footer_line(view.other_band_count),
                theme.muted,
            )))
            .style(theme.modal),
            footer,
        );
    }
}

#[cfg(test)]
#[path = "heard_by/tests/strip_summary_tests.rs"]
mod strip_summary_tests;

#[cfg(test)]
#[path = "heard_by/tests/heard_by_overlay_tests.rs"]
mod heard_by_overlay_tests;
