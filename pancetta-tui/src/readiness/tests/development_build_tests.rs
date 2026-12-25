//! PAN-588: a development-profile station shows an acknowledgeable build
//! warning that names the release build; a release build shows nothing.
use super::tests::{app, health, labels, snapshot};
use super::*;
use ratatui::{backend::TestBackend, buffer::Buffer, Terminal};

fn development_health() -> crate::app::PipelineHealth {
    crate::app::PipelineHealth {
        development_build: true,
        ..health(true, None)
    }
}

fn development_item(app: &App) -> Option<ReadinessItem> {
    readiness_items(app)
        .into_iter()
        .find(|i| i.key == ReadinessKey::DevelopmentBuild)
}

/// Every row of `buffer`, one string per row.
fn rows(buffer: &Buffer) -> Vec<String> {
    let width = usize::from(buffer.area.width);
    buffer
        .content
        .chunks(width)
        .map(|row| row.iter().map(|c| c.symbol()).collect())
        .collect()
}

#[tokio::test]
async fn development_build_shows_an_acknowledgeable_warning() {
    let mut app = app().await;
    app.station_readiness = Some(snapshot(&[]));
    app.pipeline_health = Some(development_health());

    let item = development_item(&app).expect("development build warning");
    assert_eq!(item.severity, Severity::Warning);
    assert_eq!(
        item.label,
        "⚠ DEV BUILD: DECODE YIELD REDUCED — cargo build --release"
    );
    assert_eq!(
        item.detail,
        "Development build: decode yield is reduced. Run the release build: cargo build --release -p pancetta"
    );
    assert_eq!(item.label, DEVELOPMENT_BUILD_LABEL);
    assert_eq!(item.detail, DEVELOPMENT_BUILD_DETAIL);
    assert!(item.is_acknowledgeable());
    assert!(item.is_visible());
    assert_eq!(
        readiness_items(&app)
            .iter()
            .filter(|i| i.key == ReadinessKey::DevelopmentBuild)
            .count(),
        1
    );
    assert_eq!(verdict(&app), Verdict::Ready, "a Warning never moves TX");

    // `!` acknowledges it for the session; the TX verdict stays.
    assert_eq!(app.acknowledge_readiness(), 1);
    let item = development_item(&app).expect("still listed for Shift+S");
    assert!(item.acknowledged);
    assert!(!item.is_visible());
    assert_eq!(verdict(&app), Verdict::Ready);
}

#[tokio::test]
async fn development_build_chip_fits_an_80_column_strip() {
    let mut app = app().await;
    app.station_readiness = Some(snapshot(&[]));
    app.pipeline_health = Some(development_health());

    let mut terminal = Terminal::new(TestBackend::new(80, 1)).unwrap();
    terminal
        .draw(|f| crate::ui::readiness_strip::render_readiness_strip(f, f.area(), &app))
        .unwrap();
    let strip = rows(terminal.backend().buffer()).concat();
    assert!(strip.contains("TX READY"), "{strip}");
    assert!(strip.contains(DEVELOPMENT_BUILD_LABEL), "{strip}");

    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    terminal
        .draw(|f| crate::ui::render_health_panel(f, f.area(), &app))
        .unwrap();
    let panel = rows(terminal.backend().buffer());
    assert!(
        panel
            .iter()
            .any(|row| row.contains("Development build: decode yield is reduced.")),
        "{panel:#?}"
    );
    assert!(
        panel
            .iter()
            .any(|row| row.contains("cargo build --release -p pancetta")),
        "{panel:#?}"
    );
}

/// The long chip ranks after every other warning and alert, so a warning
/// that needs action keeps its place on an 80-column strip.
#[tokio::test]
async fn development_build_chip_yields_the_strip_to_other_warnings() {
    let mut app = app().await;
    app.station_readiness = Some(snapshot(&[]));
    app.pipeline_health = Some(development_health());
    app.tx_output_default = true;

    let all = labels(&app);
    assert_eq!(
        all,
        vec![
            "⚠ TX AUDIO → SYSTEM DEFAULT".to_string(),
            DEVELOPMENT_BUILD_LABEL.to_string(),
        ]
    );

    let mut terminal = Terminal::new(TestBackend::new(80, 1)).unwrap();
    terminal
        .draw(|f| crate::ui::readiness_strip::render_readiness_strip(f, f.area(), &app))
        .unwrap();
    let strip = rows(terminal.backend().buffer()).concat();
    assert!(strip.contains("TX AUDIO → SYSTEM DEFAULT"), "{strip}");
}

#[tokio::test]
async fn release_build_shows_no_build_warning() {
    let mut app = app().await;
    app.station_readiness = Some(snapshot(&[]));
    app.pipeline_health = Some(health(true, None));

    assert!(development_item(&app).is_none());
    assert!(
        labels(&app).iter().all(|l| !l.contains("DEV BUILD")),
        "{:?}",
        labels(&app)
    );
    assert_eq!(app.acknowledge_readiness(), 0);
    assert_eq!(verdict(&app), Verdict::Ready);
}
