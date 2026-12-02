use aikyatchi::{
    Button, ButtonSize, ButtonType, ButtonVariant, ChartAnnotation, ChartOptions, ChartPoint,
    Counter, CounterOptions, LineChart, LineCurve, PickerItem, ProgressBar, ProgressOptions,
    Section, SegmentedPicker,
};
use axum::{
    extract::{Query, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
};
use chrono::DateTime;
use leptos::prelude::*;
use serde::Deserialize;

use crate::worker::usage::{HistoryPoint, Inventory, Reading, SECONDS_PER_DAY};

use super::App;

const RANGES: [u16; 5] = [7, 30, 90, 180, 365];
const GB: f64 = 1_000_000_000.0;

#[derive(Deserialize)]
pub(super) struct UsageQuery {
    days: Option<String>,
}

impl UsageQuery {
    pub fn days(&self) -> u16 {
        self.days
            .as_deref()
            .and_then(|days| days.parse().ok())
            .filter(|days| RANGES.contains(days))
            .unwrap_or(30)
    }
}

fn gigabytes(bytes: u64) -> f64 {
    bytes as f64 / GB
}

fn storage_counter(bytes: u64) -> impl IntoView {
    let below_precision = bytes > 0 && bytes < 1_000_000;
    let value = if below_precision {
        0.001
    } else {
        gigabytes(bytes)
    };
    let prefix = if below_precision { "<" } else { "" };
    let suffix = " GB";
    let options = CounterOptions {
        decimals: 3,
        prefix: prefix.into(),
        suffix: suffix.into(),
        ..Default::default()
    };
    view! {
        <span data-storage-counter="">
            {format!("{prefix}{value:.3}{suffix}")}
            <template><Counter value options /></template>
        </span>
    }
}

fn storage_chart(days: u16, history: Vec<HistoryPoint>) -> impl IntoView {
    let mut first_measured = true;
    let points: Vec<_> = history
        .into_iter()
        .filter_map(|point| {
            let date = DateTime::from_timestamp(point.day * SECONDS_PER_DAY, 0)?;
            let value = point
                .reading
                .as_ref()
                .map(|(total, _)| gigabytes(total.bytes));
            let mut chart_point = ChartPoint::new(
                date.format("%F").to_string(),
                date.format("%-d %B %Y").to_string(),
                value,
            );
            chart_point.axis_label = Some(date.format("%-d %b").to_string());
            chart_point.detail = Some(match point.reading {
                Some((total, reading)) => {
                    let source = match reading {
                        Reading::Estimated => "Estimated from file dates",
                        Reading::Measured => {
                            if first_measured {
                                first_measured = false;
                                chart_point.annotation = value.map(|value| ChartAnnotation {
                                    label: "First measured day in this range".into(),
                                    value,
                                });
                            }
                            "Measured"
                        }
                        Reading::Partial => "Partial scan",
                    };
                    let unit = if total.songs == 1 { "song" } else { "songs" };
                    format!("{source} · {} {unit}", total.songs)
                }
                None => "No reading saved".into(),
            });
            Some(chart_point)
        })
        .collect();
    let options = ChartOptions {
        height: 215,
        x_axis: aikyatchi::ChartAxis {
            title: None,
            ticks: 4,
        },
        curve: LineCurve::Smooth,
        unit: " GB".into(),
        precision: 3,
        empty_message: "No storage readings for this range.".into(),
        ..Default::default()
    };
    view! {
        <div data-storage-chart="" data-days=days.to_string()>
            <LineChart points=Signal::stored(points) options=Signal::stored(options)
                label=format!("Library storage over {days} days")
                description="Daily totals in UTC. Earlier days are estimated from the dates of files still in the library. The marker shows where measurements begin. Gaps indicate days without a reading." />
        </div>
    }
}

pub(super) fn panel(
    inventory: Option<&Inventory>,
    days: u16,
    history: Option<Vec<HistoryPoint>>,
) -> impl IntoView + use<> {
    let details = inventory.map(|inventory| {
        let library_size = storage_counter(inventory.totals.bytes);
        let disk = inventory.disk.as_ref().filter(|disk| disk.capacity > 0).map(|disk| {
            let percentage = 100.0 * disk.available.min(disk.capacity) as f64 / disk.capacity as f64;
            view! {
                <dd>
                    {storage_counter(disk.available)}" of "{storage_counter(disk.capacity)}
                    <ProgressBar value=percentage label="Free disk space" class="library-disk-progress"
                        options=Signal::stored(ProgressOptions { animate: false, ..Default::default() }) />
                </dd>
            }
        });
        let disk = disk.map(|disk| disk.into_any()).unwrap_or_else(|| view! { <dd>"Unavailable"</dd> }.into_any());
        let items = RANGES.into_iter().map(|days| PickerItem::new(days.to_string(), format!("{days} days"))).collect();
        view! {
            <dl class="library-storage-totals">
                <div><dt>"Library size"</dt><dd>{library_size}</dd></div>
                <div><dt>"Free disk space"</dt>{disk}</div>
            </dl>
            <div class="library-usage-card">
                <h3 id="library-history-heading">"Storage over time"</h3>
                <form method="get" action="/#library-usage" aria-labelledby="library-history-heading"
                    class="library-history-form" data-storage-range="">
                    <SegmentedPicker name="days" label="History range" items selected=Signal::stored(days.to_string())
                        size=ButtonSize::Small drag_select=false />
                    <span data-storage-apply="">
                        <Button kind=ButtonType::Submit variant=ButtonVariant::Outline>"Apply range"</Button>
                    </span>
                </form>
                <p class="ak-visually-hidden" data-storage-status="" role="status"></p>
                <div data-storage-history="">
                    {history.map(|history| storage_chart(days, history).into_any()).unwrap_or_else(|| {
                        view! { <p>"Could not load storage history."</p> }.into_any()
                    })}
                </div>
            </div>
        }
    });
    view! {
        <Section title="Storage and usage" flush=true attr:id="library-usage">
            {details.map(|view| view.into_any()).unwrap_or_else(|| {
                view! { <p>"Could not read library storage."</p> }.into_any()
            })}
        </Section>
    }
}

pub(super) async fn history(State(app): State<App>, Query(query): Query<UsageQuery>) -> Response {
    let days = query.days();
    let result = async { app.usage.snapshot().await?.history(&app.store, days).await }.await;
    match result {
        Ok(history) => {
            let chart = Owner::new().with(|| storage_chart(days, history).to_html());
            ([(header::CACHE_CONTROL, "no-store")], Html(chart)).into_response()
        }
        Err(error) => {
            eprintln!("Read library storage history: {error:#}");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "Could not load storage history",
            )
                .into_response()
        }
    }
}
