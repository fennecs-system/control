//! Pure HTML/SVG renderer for the Usage / Monitor page. Zero `State` dependency.
use crate::html::escape;
use std::collections::BTreeMap;
use std::fmt::Write;

#[derive(Default, Clone, Copy)]
pub struct TokenCounts {
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Default, Clone)]
pub struct Summary {
    pub attempts: u64,
    pub measured: u64,
    pub running: u64,
    pub pending: u64,
    pub partial: u64,
    pub no_call: u64,
    pub completed: u64,
    pub failed: u64,
    pub interrupted: u64,
    pub tokens: TokenCounts,
}

pub struct RunningAttempt {
    pub run: String,
    pub provider: String,
    pub model: String,
    pub served: Option<String>,
    pub tokens: Option<TokenCounts>,
    pub unrecorded: bool,
}

#[derive(Default)]
pub struct Page {
    pub chats: usize,
    pub runs: usize,
    pub genes: usize,
    pub overall: Summary,
    pub people: BTreeMap<String, Summary>,
    pub models: BTreeMap<String, Summary>,
    pub days: BTreeMap<String, Summary>,
    pub daily: BTreeMap<u64, u64>,
    pub running: Vec<RunningAttempt>,
    pub legacy: usize,
}

impl Page {
    pub fn render(&self, today: u64) -> String {
        let (overall, legacy) = (&self.overall, self.legacy);
        let mut html = format!(
            "<h2>Usage</h2><div class='metrics usage-summary' aria-label='Node summary'><div><b>{}</b><span>DMS</span></div><div><b>{}</b><span>RUNS</span></div><div><b>{}</b><span>GENES</span></div></div>",
            self.chats, self.runs, self.genes
        );
        html.push_str(&heatmap(&self.daily, today));
        html.push_str(&running(&self.running));
        html.push_str(&outcomes(&self.models));
        html.push_str(&format!(
            "<details class='record'><summary>Token accounting</summary><div class='metrics'><div><b>{}</b><span>INPUT</span></div><div><b>{}</b><span>OUTPUT</span></div><div><b>{}/{}</b><span>MEASURED ATTEMPTS</span></div></div><p class='muted'>Cached input: {} · running (totals so far): {} · unknown attempts: {} · partial (stopped mid-turn, lower bound): {} · no model call: {} · older runs without tracking: {legacy}</p><p class='muted'>Cached tokens are part of input. Counts are provider-reported; subscription billing is not estimated.</p></details>",
            overall.tokens.input_tokens,
            overall.tokens.output_tokens,
            overall.measured,
            overall.attempts,
            overall.tokens.cached_input_tokens,
            overall.running,
            overall.attempts - overall.measured - overall.pending,
            overall.partial,
            overall.no_call,
        ));
        html.push_str(&table("By person", &self.people));
        html.push_str(&table("By provider / requested model", &self.models));
        html.push_str(&table("By day (UTC)", &self.days));
        html.push_str(
            "<p class='muted'>Per-turn attempts and tokens are in <a href='/bots/history?expand=1'>History ↗</a>.</p>",
        );
        html
    }
}

fn table(title: &str, groups: &BTreeMap<String, Summary>) -> String {
    let mut html = format!(
        "<details class='record'><summary>{title}</summary><div class='usage-scroll'><table class='usage-table'><thead><tr><th>Group</th><th>Input</th><th>Cached</th><th>Output</th><th>Measured</th></tr></thead><tbody>"
    );
    for (name, sum) in groups {
        html.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}/{}</td></tr>",
            escape(name),
            sum.tokens.input_tokens,
            sum.tokens.cached_input_tokens,
            sum.tokens.output_tokens,
            sum.measured,
            sum.attempts
        ));
    }
    html.push_str("</tbody></table></div></details>");
    html
}

pub fn outcomes(models: &BTreeMap<String, Summary>) -> String {
    let mut rows: Vec<_> = models.iter().collect();
    rows.sort_unstable_by(|(a, x), (b, y)| y.attempts.cmp(&x.attempts).then_with(|| a.cmp(b)));
    let mut html = String::from("<figure class='usage-outcomes'><figcaption>Attempt outcomes</figcaption>");
    if rows.is_empty() {
        html.push_str("<p class='muted'>No recorded attempts yet.</p></figure>");
        return html;
    }
    for (name, sum) in rows.iter().take(6) {
        let other = sum.attempts - sum.completed - sum.failed - sum.interrupted;
        let label = format!(
            "{}: {} completed, {} failed, {} interrupted, {} other attempts",
            name, sum.completed, sum.failed, sum.interrupted, other
        );
        let _ = write!(
            html,
            "<div class='usage-outcome-row'><div><span>{}</span><span>{} attempts</span></div><svg viewBox='0 0 100 3' preserveAspectRatio='none' role='img' aria-label='{}'><title>{}</title>",
            escape(name),
            sum.attempts,
            escape(&label),
            escape(&label)
        );
        let mut offset = 0.0;
        for (class, count) in [
            ("completed", sum.completed),
            ("failed", sum.failed),
            ("interrupted", sum.interrupted),
            ("other", other),
        ] {
            let width = count as f64 / sum.attempts as f64 * 100.0;
            if count > 0 {
                let _ = write!(
                    html,
                    "<rect x='{offset:.4}' y='0' width='{width:.4}' height='3' class='usage-outcome-{class}'/>"
                );
            }
            offset += width;
        }
        html.push_str("</svg></div>");
    }
    html.push_str("<div class='usage-outcome-legend'><span class='usage-outcome-completed'>Completed</span><span class='usage-outcome-failed'>Failed</span><span class='usage-outcome-interrupted'>Interrupted</span><span class='usage-outcome-other'>Other / active</span></div><p class='muted'>Attempt status, not verified task success.</p>");
    if rows.len() > 6 {
        html.push_str("<p class='muted'>Six most-used models; all models below.</p>");
    }
    html.push_str("</figure>");
    html
}

fn running(attempts: &[RunningAttempt]) -> String {
    let mut rows = String::new();
    for attempt in attempts {
        let cell = |n: Option<u64>| n.map_or_else(|| "—".to_owned(), |n| n.to_string());
        let served = attempt
            .served
            .as_deref()
            .map(|m| format!(" (served: {})", escape(m)))
            .unwrap_or_default();
        let _ = write!(
            rows,
            "<tr><td>{}</td><td>{} · {}{served}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            escape(&attempt.run),
            escape(&attempt.provider),
            escape(&attempt.model),
            cell(attempt.tokens.map(|t| t.input_tokens)),
            cell(attempt.tokens.map(|t| t.cached_input_tokens)),
            cell(attempt.tokens.map(|t| t.output_tokens)),
            if attempt.tokens.is_some() {
                "so far"
            } else if attempt.unrecorded {
                "no model call yet"
            } else {
                "not reported yet"
            }
        );
    }
    if rows.is_empty() {
        return rows;
    }
    format!(
        "<details class='record' open><summary>Running now</summary><div class='usage-scroll'><table class='usage-table'><thead><tr><th>Run</th><th>Provider / model</th><th>Input</th><th>Cached</th><th>Output</th><th>Usage</th></tr></thead><tbody>{rows}</tbody></table></div><p class='muted'>Live totals reported so far: after every model call on local endpoints and Claude; Codex reports at the end of its turn.</p></details>"
    )
}

const WEEKS: u64 = 26;

pub fn heatmap(daily: &BTreeMap<u64, u64>, today: u64) -> String {
    let start = today.saturating_sub((today + 4) % 7 + (WEEKS - 1) * 7);
    let max = daily.range(start..=today).map(|(_, tokens)| *tokens).max().unwrap_or(0);
    let cells = (start..=today)
        .map(|day| {
            let tokens = daily.get(&day).copied().unwrap_or(0);
            let level = if tokens == 0 {
                0
            } else {
                1 + (3 * tokens / max.max(1)).min(3)
            };
            format!(
                "<span class='l{level}' title='{}: {tokens} tokens'></span>",
                day_label(day * 86400)
            )
        })
        .collect::<String>();
    let legend = (0..5)
        .map(|level| format!("<span class='l{level}'></span>"))
        .collect::<String>();
    format!(
        "<section class='usage-graph'><div class='usage-heatmap' role='img' aria-label='Tokens per day over the last {WEEKS} weeks'>{cells}</div><p class='usage-legend muted'>Less {legend} More · tokens per day (UTC)</p></section>"
    )
}

/// Gregorian civil date (`YYYY-MM-DD`, UTC) from Unix seconds.
pub fn day_label(timestamp: u64) -> String {
    let z = (timestamp / 86400).min(i64::MAX as u64 / 2) as i64 + 719468;
    let era = z / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}
