//! Self-contained, active-content-free HTML export for canvas snapshots.
//!
//! Every document or metadata string is escaped before entering HTML or SVG.
//! Markdown is displayed as escaped text, evidence references are opaque text,
//! and charts include their complete source data in accessible tables.

use std::collections::BTreeMap;
use std::fmt;

use crate::canvas::{
    CanvasBlock, CanvasChartSeries, CanvasChartType, CanvasDocument, CanvasError, CanvasEvidence,
    CanvasMetricTone, CanvasTextFormat, CanvasVersionMetadata, MAX_CANVAS_EXPORT_BYTES,
};

/// Why an HTML snapshot could not be rendered consistently and safely.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CanvasExportError {
    InvalidDocument(CanvasError),
    SnapshotVersionMismatch {
        document_version: u64,
        metadata_version: u64,
    },
    OutputTooLarge {
        max_bytes: usize,
    },
}

impl fmt::Display for CanvasExportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDocument(error) => write!(formatter, "invalid canvas document: {error}"),
            Self::SnapshotVersionMismatch {
                document_version,
                metadata_version,
            } => write!(
                formatter,
                "canvas document version {document_version} does not match export metadata version {metadata_version}"
            ),
            Self::OutputTooLarge { max_bytes } => write!(
                formatter,
                "rendered canvas exceeded the {max_bytes}-byte export limit"
            ),
        }
    }
}

impl std::error::Error for CanvasExportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidDocument(error) => Some(error),
            Self::SnapshotVersionMismatch { .. } | Self::OutputTooLarge { .. } => None,
        }
    }
}

struct BoundedHtml {
    inner: String,
    max_bytes: usize,
}

impl Default for BoundedHtml {
    fn default() -> Self {
        Self {
            inner: String::with_capacity(32_768.min(MAX_CANVAS_EXPORT_BYTES)),
            max_bytes: MAX_CANVAS_EXPORT_BYTES,
        }
    }
}

impl BoundedHtml {
    #[cfg(test)]
    fn with_limit(max_bytes: usize) -> Self {
        Self {
            inner: String::new(),
            max_bytes,
        }
    }

    fn push_str(&mut self, value: &str) -> Result<(), CanvasExportError> {
        if value.len() > self.max_bytes.saturating_sub(self.inner.len()) {
            return Err(CanvasExportError::OutputTooLarge {
                max_bytes: self.max_bytes,
            });
        }
        self.inner.push_str(value);
        Ok(())
    }

    fn push(&mut self, value: char) -> Result<(), CanvasExportError> {
        let mut encoded = [0; 4];
        self.push_str(value.encode_utf8(&mut encoded))
    }

    fn finish(self) -> String {
        debug_assert!(self.inner.len() <= self.max_bytes);
        self.inner
    }
}

/// Render one validated document and matching version metadata as local HTML.
///
/// The output has inline CSS and SVG only: no scripts, links, remote resources,
/// raw HTML, or Markdown-generated markup. Calling it twice with the same
/// snapshot returns byte-identical HTML.
pub fn render_canvas_html(
    document: &CanvasDocument,
    version: &CanvasVersionMetadata,
) -> Result<String, CanvasExportError> {
    document
        .validate()
        .map_err(CanvasExportError::InvalidDocument)?;
    if document.version != version.version {
        return Err(CanvasExportError::SnapshotVersionMismatch {
            document_version: document.version,
            metadata_version: version.version,
        });
    }

    let evidence_by_id: BTreeMap<&str, &CanvasEvidence> = document
        .evidence
        .iter()
        .map(|evidence| (evidence.id.as_str(), evidence))
        .collect();
    let mut output = BoundedHtml::default();
    output.push_str(REPORT_HEAD)?;
    output.push_str("<title>")?;
    push_escaped(&mut output, &document.title)?;
    output.push_str("</title><style>")?;
    output.push_str(REPORT_THEME_CSS)?;
    output.push_str(REPORT_CSS)?;
    output.push_str("</style></head><body>")?;

    output
        .push_str("<header class=\"report-header\"><p class=\"eyebrow\">Canvas report</p><h1>")?;
    push_escaped(&mut output, &document.title)?;
    output.push_str("</h1>")?;
    if let Some(summary) = &document.summary {
        output.push_str("<p class=\"report-summary\">")?;
        push_multiline_escaped(&mut output, summary)?;
        output.push_str("</p>")?;
    }
    output.push_str("<dl class=\"report-meta\"><div><dt>Version</dt><dd>")?;
    push_display(&mut output, version.version)?;
    output.push_str("</dd></div><div><dt>Canvas ID</dt><dd><code>")?;
    push_escaped(&mut output, &version.canvas_id)?;
    output.push_str("</code></dd></div><div><dt>Change</dt><dd>")?;
    push_escaped(&mut output, &version.change_summary)?;
    output.push_str("</dd></div><div><dt>Recorded</dt><dd>")?;
    push_escaped(&mut output, &version.created_at)?;
    output.push_str("</dd></div>")?;
    if let Some(run_id) = &version.created_by_run_id {
        output.push_str("<div><dt>Run</dt><dd><code>")?;
        push_escaped(&mut output, run_id)?;
        output.push_str("</code></dd></div>")?;
    }
    if let Some(call_id) = &version.created_by_call_id {
        output.push_str("<div><dt>Call</dt><dd><code>")?;
        push_escaped(&mut output, call_id)?;
        output.push_str("</code></dd></div>")?;
    }
    output.push_str("</dl></header><main class=\"canvas-report\">")?;

    if document.blocks.is_empty() {
        output.push_str("<p class=\"empty-state\">This canvas has no blocks.</p>")?;
    }
    for (block_index, block) in document.blocks.iter().enumerate() {
        render_block(&mut output, block, block_index, &evidence_by_id)?;
    }
    if !document.evidence.is_empty() {
        output.push_str("<details class=\"evidence-index\"><summary>Evidence details (")?;
        push_display(&mut output, document.evidence.len())?;
        output.push_str(")</summary><div class=\"evidence-grid\">")?;
        for evidence in &document.evidence {
            render_evidence_card(&mut output, evidence)?;
        }
        output.push_str("</div></details>")?;
    }
    output.push_str("</main><footer class=\"report-footer\">Self-contained canvas snapshot; no external resources are loaded.</footer></body></html>\n")?;
    Ok(output.finish())
}

fn render_block(
    output: &mut BoundedHtml,
    block: &CanvasBlock,
    block_index: usize,
    evidence_by_id: &BTreeMap<&str, &CanvasEvidence>,
) -> Result<(), CanvasExportError> {
    match block {
        CanvasBlock::Metric {
            label,
            value,
            delta,
            tone,
            ..
        } => {
            output.push_str(
                "<section class=\"canvas-block metric-block\"><article class=\"metric-card ",
            )?;
            output.push_str(metric_tone_class(*tone))?;
            output.push_str("\"><h2>")?;
            push_escaped(output, label)?;
            output.push_str("</h2><p class=\"metric-value\">")?;
            push_escaped(output, value)?;
            output.push_str("</p>")?;
            if let Some(delta) = delta {
                output.push_str("<p class=\"metric-delta\">")?;
                push_escaped(output, delta)?;
                output.push_str("</p>")?;
            }
            output.push_str("</article></section>")?;
        }
        CanvasBlock::Comparison { columns, rows, .. } => {
            output.push_str("<section class=\"canvas-block\"><h2>Comparison</h2><div class=\"table-scroll\"><table><thead><tr>")?;
            for column in columns {
                output.push_str("<th scope=\"col\">")?;
                push_escaped(output, column)?;
                output.push_str("</th>")?;
            }
            output.push_str("</tr></thead><tbody>")?;
            for row in rows {
                output.push_str("<tr>")?;
                for cell in &row.cells {
                    output.push_str("<td>")?;
                    push_multiline_escaped(output, cell)?;
                    output.push_str("</td>")?;
                }
                output.push_str("</tr>")?;
            }
            output.push_str("</tbody></table></div></section>")?;
        }
        CanvasBlock::Chart {
            chart_type,
            labels,
            series,
            ..
        } => return render_chart(output, *chart_type, labels, series, block_index),
        CanvasBlock::Timeline { entries, .. } => {
            output.push_str(
                "<section class=\"canvas-block\"><h2>Timeline</h2><ol class=\"timeline\">",
            )?;
            for entry in entries {
                output.push_str("<li><time datetime=\"")?;
                push_escaped(output, &entry.date.to_string())?;
                output.push_str("\">")?;
                push_escaped(output, &entry.date.to_string())?;
                output.push_str("</time><div class=\"timeline-body\"><h3>")?;
                push_escaped(output, &entry.title)?;
                output.push_str("</h3><p>")?;
                push_multiline_escaped(output, &entry.description)?;
                output.push_str("</p>")?;
                if !entry.evidence_ids.is_empty() {
                    output.push_str("<ul class=\"evidence-ref-list\">")?;
                    for evidence_id in &entry.evidence_ids {
                        if let Some(evidence) = evidence_by_id.get(evidence_id.as_str()) {
                            output.push_str("<li><span>")?;
                            push_escaped(output, &evidence.label)?;
                            output.push_str("</span> <code>")?;
                            push_escaped(output, &evidence.reference)?;
                            output.push_str("</code></li>")?;
                        }
                    }
                    output.push_str("</ul>")?;
                }
                output.push_str("</div></li>")?;
            }
            output.push_str("</ol></section>")?;
        }
        CanvasBlock::EvidenceGallery { evidence_ids, .. } => {
            output.push_str("<section class=\"canvas-block\"><h2>Evidence gallery</h2><div class=\"evidence-grid\">")?;
            for evidence_id in evidence_ids {
                if let Some(evidence) = evidence_by_id.get(evidence_id.as_str()) {
                    render_evidence_card(output, evidence)?;
                }
            }
            output.push_str("</div></section>")?;
        }
        CanvasBlock::Text { format, text, .. } => {
            output
                .push_str("<section class=\"canvas-block text-block\"><p class=\"text-format\">")?;
            output.push_str(match format {
                CanvasTextFormat::Plain => "Plain text",
                CanvasTextFormat::Markdown => "Markdown source",
            })?;
            output.push_str("</p><div class=\"text-content\"><p>")?;
            push_multiline_escaped(output, text)?;
            output.push_str("</p></div></section>")?;
        }
    }
    Ok(())
}

fn render_evidence_card(
    output: &mut BoundedHtml,
    evidence: &CanvasEvidence,
) -> Result<(), CanvasExportError> {
    output.push_str("<article class=\"evidence-card\"><p class=\"evidence-kind\">")?;
    output.push_str(match evidence.kind {
        crate::canvas::CanvasEvidenceKind::WikiPage => "Wiki page",
        crate::canvas::CanvasEvidenceKind::KnowledgeSource => "Knowledge source",
        crate::canvas::CanvasEvidenceKind::WorkspaceFile => "Workspace file",
        crate::canvas::CanvasEvidenceKind::Subtask => "Subtask",
    })?;
    output.push_str("</p><h3>")?;
    push_escaped(output, &evidence.label)?;
    output.push_str("</h3><p class=\"evidence-reference\"><code>")?;
    push_escaped(output, &evidence.reference)?;
    output.push_str("</code></p>")?;
    if let Some(excerpt) = &evidence.excerpt {
        output.push_str("<blockquote><p>")?;
        push_multiline_escaped(output, excerpt)?;
        output.push_str("</p></blockquote>")?;
    }
    output.push_str("<p class=\"evidence-id\">Evidence ID <code>")?;
    push_escaped(output, &evidence.id)?;
    output.push_str("</code></p></article>")?;
    Ok(())
}

fn render_chart(
    output: &mut BoundedHtml,
    chart_type: CanvasChartType,
    labels: &[String],
    series: &[CanvasChartSeries],
    block_index: usize,
) -> Result<(), CanvasExportError> {
    let chart_name = match chart_type {
        CanvasChartType::Bar => "Bar chart",
        CanvasChartType::Line => "Line chart",
    };
    output.push_str("<section class=\"canvas-block chart-block\"><h2>")?;
    output.push_str(chart_name)?;
    output.push_str("</h2>")?;
    if labels.is_empty() || series.is_empty() {
        output.push_str("<p class=\"empty-state\">No chart data.</p></section>")?;
        return Ok(());
    }

    let (visible, notice) = visible_series(series);
    if let Some(notice) = notice {
        output.push_str("<p class=\"chart-notice\">")?;
        push_escaped(output, &notice)?;
        output.push_str("</p>")?;
    }
    if visible.len() >= 2 {
        output.push_str("<ul class=\"chart-legend\" aria-label=\"Chart series\">")?;
        for (index, series) in visible.iter().enumerate() {
            output.push_str("<li><span class=\"legend-key series-")?;
            push_display(output, index + 1)?;
            output.push_str("\" aria-hidden=\"true\"></span>")?;
            push_escaped(output, &series.name)?;
            output.push_str("</li>")?;
        }
        output.push_str("</ul>")?;
    }
    render_svg(output, chart_type, labels, &visible, block_index)?;
    output.push_str("<details class=\"chart-data\"><summary>Chart data — all original series</summary><div class=\"table-scroll\"><table><thead><tr><th scope=\"col\">Label</th>")?;
    for series in series {
        output.push_str("<th scope=\"col\">")?;
        push_escaped(output, &series.name)?;
        output.push_str("</th>")?;
    }
    output.push_str("</tr></thead><tbody>")?;
    for (label_index, label) in labels.iter().enumerate() {
        output.push_str("<tr><th scope=\"row\">")?;
        push_escaped(output, label)?;
        output.push_str("</th>")?;
        for series in series {
            output.push_str("<td>")?;
            push_escaped(output, &format_number(series.values[label_index]))?;
            output.push_str("</td>")?;
        }
        output.push_str("</tr>")?;
    }
    output.push_str("</tbody></table></div></details></section>")?;
    Ok(())
}

/// Keep four identifiable slots. Folding is used only when its sums stay finite.
fn visible_series(series: &[CanvasChartSeries]) -> (Vec<CanvasChartSeries>, Option<String>) {
    if series.len() <= 4 {
        return (series.to_vec(), None);
    }
    let mut other_values = vec![0.0; series[0].values.len()];
    let mut finite = true;
    for source in &series[3..] {
        for (target, value) in other_values.iter_mut().zip(&source.values) {
            *target += *value;
            if !target.is_finite() {
                finite = false;
            }
        }
    }
    if finite {
        let mut visible = series[..3].to_vec();
        visible.push(CanvasChartSeries {
            name: "Other".to_owned(),
            values: other_values,
        });
        let notice = format!(
            "Series 4 through {} are summed into Other in the SVG. The table retains every original series.",
            series.len()
        );
        (visible, Some(notice))
    } else {
        let notice = format!(
            "The SVG shows the first 4 of {} series because an Other sum would not stay finite. The table retains every original series.",
            series.len()
        );
        (series[..4].to_vec(), Some(notice))
    }
}

fn render_svg(
    output: &mut BoundedHtml,
    chart_type: CanvasChartType,
    labels: &[String],
    series: &[CanvasChartSeries],
    block_index: usize,
) -> Result<(), CanvasExportError> {
    const WIDTH: f64 = 960.0;
    const HEIGHT: f64 = 380.0;
    const LEFT: f64 = 88.0;
    const TOP: f64 = 24.0;
    const PLOT_WIDTH: f64 = 840.0;
    const PLOT_HEIGHT: f64 = 240.0;
    const BOTTOM: f64 = TOP + PLOT_HEIGHT;

    let mut minimum = 0.0_f64;
    let mut maximum = 0.0_f64;
    let mut scale = 0.0_f64;
    for value in series.iter().flat_map(|series| &series.values) {
        minimum = minimum.min(*value);
        maximum = maximum.max(*value);
        scale = scale.max(value.abs());
    }
    if scale == 0.0 {
        scale = 1.0;
    }
    let minimum_scaled = (minimum / scale).min(0.0);
    let mut maximum_scaled = (maximum / scale).max(0.0);
    if minimum_scaled == maximum_scaled {
        maximum_scaled = 1.0;
    }
    let range_scaled = maximum_scaled - minimum_scaled;
    let y_for = |value: f64| {
        let scaled = value / scale;
        TOP + (maximum_scaled - scaled) / range_scaled * PLOT_HEIGHT
    };

    output.push_str("<div class=\"svg-wrap\"><svg viewBox=\"0 0 ")?;
    push_display(output, WIDTH)?;
    output.push(' ')?;
    push_display(output, HEIGHT)?;
    output.push_str("\" role=\"img\" aria-labelledby=\"chart-title-")?;
    push_display(output, block_index)?;
    output.push_str(" chart-description-")?;
    push_display(output, block_index)?;
    output.push_str("\"><title id=\"chart-title-")?;
    push_display(output, block_index)?;
    output.push_str("\">")?;
    output.push_str(match chart_type {
        CanvasChartType::Bar => "Bar chart",
        CanvasChartType::Line => "Line chart",
    })?;
    output.push_str("</title><desc id=\"chart-description-")?;
    push_display(output, block_index)?;
    output.push_str("\">One shared value axis. Complete labels and values follow in the chart data table.</desc>")?;

    for tick in 0..=4 {
        let fraction = f64::from(tick) / 4.0;
        let scaled = minimum_scaled + fraction * range_scaled;
        let value = scaled * scale;
        let y = BOTTOM - fraction * PLOT_HEIGHT;
        output.push_str("<line class=\"grid-line\" x1=\"88\" x2=\"928\" y1=\"")?;
        push_coordinate(output, y)?;
        output.push_str("\" y2=\"")?;
        push_coordinate(output, y)?;
        output.push_str("\"></line><text class=\"axis-label\" x=\"78\" y=\"")?;
        push_coordinate(output, y + 4.0)?;
        output.push_str("\" text-anchor=\"end\">")?;
        push_escaped(output, &format_number(value))?;
        output.push_str("</text>")?;
    }
    let zero_y = y_for(0.0);
    output.push_str("<line class=\"zero-line\" x1=\"88\" x2=\"928\" y1=\"")?;
    push_coordinate(output, zero_y)?;
    output.push_str("\" y2=\"")?;
    push_coordinate(output, zero_y)?;
    output.push_str("\"></line>")?;

    match chart_type {
        CanvasChartType::Bar => {
            let slot_width = PLOT_WIDTH / labels.len() as f64;
            let bar_width = ((slot_width * 0.82 / series.len() as f64) - 2.0).clamp(1.0, 24.0);
            let group_width = series.len() as f64 * (bar_width + 2.0) - 2.0;
            for (label_index, label) in labels.iter().enumerate() {
                let group_start =
                    LEFT + label_index as f64 * slot_width + (slot_width - group_width) / 2.0;
                for (series_index, series) in series.iter().enumerate() {
                    let value = series.values[label_index];
                    let x = group_start + series_index as f64 * (bar_width + 2.0);
                    let value_y = y_for(value);
                    output.push_str("<g class=\"bar-mark series-")?;
                    push_display(output, series_index + 1)?;
                    output.push_str("\"><title>")?;
                    push_escaped(output, label)?;
                    output.push_str(" — ")?;
                    push_escaped(output, &series.name)?;
                    output.push_str(": ")?;
                    push_escaped(output, &format_number(value))?;
                    output.push_str("</title>")?;
                    if (value_y - zero_y).abs() < 0.001 {
                        output.push_str("<line class=\"zero-mark\" x1=\"")?;
                        push_coordinate(output, x)?;
                        output.push_str("\" x2=\"")?;
                        push_coordinate(output, x + bar_width)?;
                        output.push_str("\" y1=\"")?;
                        push_coordinate(output, zero_y)?;
                        output.push_str("\" y2=\"")?;
                        push_coordinate(output, zero_y)?;
                        output.push_str("\"></line>")?;
                    } else {
                        output.push_str("<path d=\"")?;
                        output.push_str(&bar_path(x, zero_y, value_y, bar_width))?;
                        output.push_str("\"></path>")?;
                    }
                    output.push_str("</g>")?;
                }
            }
        }
        CanvasChartType::Line => {
            for (series_index, series) in series.iter().enumerate() {
                let x_for = |index: usize| {
                    if labels.len() == 1 {
                        LEFT + PLOT_WIDTH / 2.0
                    } else {
                        LEFT + index as f64 / (labels.len() - 1) as f64 * PLOT_WIDTH
                    }
                };
                output.push_str("<polyline class=\"line-mark series-")?;
                push_display(output, series_index + 1)?;
                output.push_str("\" points=\"")?;
                for (index, value) in series.values.iter().enumerate() {
                    if index > 0 {
                        output.push(' ')?;
                    }
                    push_coordinate(output, x_for(index))?;
                    output.push(',')?;
                    push_coordinate(output, y_for(*value))?;
                }
                output.push_str("\"></polyline>")?;
                for (index, value) in series.values.iter().enumerate() {
                    let x = x_for(index);
                    let y = y_for(*value);
                    output.push_str("<circle class=\"point-mark series-")?;
                    push_display(output, series_index + 1)?;
                    output.push_str("\" cx=\"")?;
                    push_coordinate(output, x)?;
                    output.push_str("\" cy=\"")?;
                    push_coordinate(output, y)?;
                    output.push_str("\" r=\"4\"><title>")?;
                    push_escaped(output, &labels[index])?;
                    output.push_str(" — ")?;
                    push_escaped(output, &series.name)?;
                    output.push_str(": ")?;
                    push_escaped(output, &format_number(*value))?;
                    output.push_str("</title></circle><circle class=\"point-hit\" cx=\"")?;
                    push_coordinate(output, x)?;
                    output.push_str("\" cy=\"")?;
                    push_coordinate(output, y)?;
                    output.push_str("\" r=\"12\"><title>")?;
                    push_escaped(output, &labels[index])?;
                    output.push_str(" — ")?;
                    push_escaped(output, &series.name)?;
                    output.push_str(": ")?;
                    push_escaped(output, &format_number(*value))?;
                    output.push_str("</title></circle>")?;
                }
            }
        }
    }

    let label_stride = labels.len().div_ceil(12);
    for (index, label) in labels.iter().enumerate() {
        if index % label_stride != 0 && index + 1 != labels.len() {
            continue;
        }
        let x = match chart_type {
            CanvasChartType::Bar => LEFT + (index as f64 + 0.5) * PLOT_WIDTH / labels.len() as f64,
            CanvasChartType::Line if labels.len() == 1 => LEFT + PLOT_WIDTH / 2.0,
            CanvasChartType::Line => LEFT + index as f64 / (labels.len() - 1) as f64 * PLOT_WIDTH,
        };
        output.push_str("<text class=\"x-label\" x=\"")?;
        push_coordinate(output, x)?;
        output.push_str("\" y=\"286\" text-anchor=\"end\" transform=\"rotate(-35 ")?;
        push_coordinate(output, x)?;
        output.push_str(" 286)\">")?;
        push_escaped(output, label)?;
        output.push_str("</text>")?;
    }
    output.push_str("</svg></div>")?;
    if label_stride > 1 {
        output.push_str("<p class=\"axis-notice\">X-axis labels are sampled for legibility; every label appears in the table.</p>")?;
    }
    Ok(())
}

fn bar_path(x: f64, baseline: f64, tip: f64, width: f64) -> String {
    let radius = 4.0_f64.min(width / 2.0).min((tip - baseline).abs() / 2.0);
    let right = x + width;
    if tip < baseline {
        format!(
            "M{x:.3},{baseline:.3} L{x:.3},{top_curve:.3} Q{x:.3},{tip:.3} {left_cap:.3},{tip:.3} L{right_cap:.3},{tip:.3} Q{right:.3},{tip:.3} {right:.3},{top_curve:.3} L{right:.3},{baseline:.3} Z",
            top_curve = tip + radius,
            left_cap = x + radius,
            right_cap = right - radius,
        )
    } else {
        format!(
            "M{x:.3},{baseline:.3} L{x:.3},{bottom_curve:.3} Q{x:.3},{tip:.3} {left_cap:.3},{tip:.3} L{right_cap:.3},{tip:.3} Q{right:.3},{tip:.3} {right:.3},{bottom_curve:.3} L{right:.3},{baseline:.3} Z",
            bottom_curve = tip - radius,
            left_cap = x + radius,
            right_cap = right - radius,
        )
    }
}

fn metric_tone_class(tone: Option<CanvasMetricTone>) -> &'static str {
    match tone {
        None | Some(CanvasMetricTone::Neutral) => "tone-neutral",
        Some(CanvasMetricTone::Positive) => "tone-positive",
        Some(CanvasMetricTone::Negative) => "tone-negative",
        Some(CanvasMetricTone::Warning) => "tone-warning",
    }
}

fn push_escaped(output: &mut BoundedHtml, value: &str) -> Result<(), CanvasExportError> {
    for character in value.chars() {
        push_escaped_char(output, character)?;
    }
    Ok(())
}

fn push_escaped_char(output: &mut BoundedHtml, character: char) -> Result<(), CanvasExportError> {
    match character {
        '&' => output.push_str("&amp;")?,
        '<' => output.push_str("&lt;")?,
        '>' => output.push_str("&gt;")?,
        '"' => output.push_str("&quot;")?,
        '\'' => output.push_str("&#39;")?,
        character => output.push(character)?,
    }
    Ok(())
}

fn push_multiline_escaped(output: &mut BoundedHtml, value: &str) -> Result<(), CanvasExportError> {
    let mut characters = value.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\r' => {
                if characters.peek() == Some(&'\n') {
                    characters.next();
                }
                output.push_str("<br>")?;
            }
            '\n' => output.push_str("<br>")?,
            character => push_escaped_char(output, character)?,
        }
    }
    Ok(())
}

fn push_display(
    output: &mut BoundedHtml,
    value: impl fmt::Display,
) -> Result<(), CanvasExportError> {
    output.push_str(&value.to_string())
}

fn push_coordinate(output: &mut BoundedHtml, value: f64) -> Result<(), CanvasExportError> {
    output.push_str(&format!("{value:.3}"))
}

fn format_number(value: f64) -> String {
    if value == 0.0 {
        "0".to_owned()
    } else {
        value.to_string()
    }
}

pub(crate) const REPORT_HEAD: &str = concat!(
    "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">",
    "<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">",
    "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; script-src 'none'; img-src 'none'; font-src 'none'; connect-src 'none'; base-uri 'none'; form-action 'none'; style-src 'unsafe-inline'\">",
);

pub(crate) const REPORT_THEME_CSS: &str = r#"
:root{color-scheme:light dark;--bg:#f4f6f8;--surface:#fff;--surface-alt:#f8fafc;--ink:#17212b;--muted:#536273;--border:#dce2e8;--grid:#e7ebef;--series-1:#2a78d6;--series-2:#eb6834;--series-3:#1baf7a;--series-4:#eda100;--positive:#18794e;--negative:#b42318;--warning:#8a5700;--shadow:0 8px 30px rgba(23,33,43,.07)}
@media(prefers-color-scheme:dark){:root{--bg:#0f151b;--surface:#17212b;--surface-alt:#1c2732;--ink:#edf2f7;--muted:#b0bdcb;--border:#354351;--grid:#2b3743;--series-1:#3987e5;--series-2:#d95926;--series-3:#199e70;--series-4:#c98500;--positive:#55c895;--negative:#ff9b8f;--warning:#efbd62;--shadow:none}}"#;

const REPORT_CSS: &str = r#"
*{box-sizing:border-box}html{background:var(--bg)}body{margin:0;color:var(--ink);background:var(--bg);font:16px/1.55 -apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif}code{font-family:ui-monospace,SFMono-Regular,Consolas,monospace;overflow-wrap:anywhere}.report-header,.canvas-report,.report-footer{width:min(1120px,calc(100% - 32px));margin:auto}.report-header{padding:48px 0 24px}.eyebrow,.text-format,.evidence-kind{margin:0 0 8px;color:var(--muted);font-size:12px;font-weight:700;letter-spacing:.12em;text-transform:uppercase}h1{margin:0;font-size:clamp(30px,5vw,48px);line-height:1.12;letter-spacing:-.035em}h2{margin:0 0 16px;font-size:20px;line-height:1.3}h3{margin:0 0 8px;font-size:16px}.report-summary{max-width:760px;margin:18px 0 0;color:var(--muted);font-size:18px}.report-meta{display:flex;flex-wrap:wrap;gap:12px 28px;margin:28px 0 0}.report-meta div{min-width:120px}.report-meta dt{color:var(--muted);font-size:12px;font-weight:600}.report-meta dd{margin:2px 0 0}.canvas-report{display:grid;gap:20px;padding-bottom:40px}.canvas-block,.evidence-index{min-width:0;padding:24px;border:1px solid var(--border);border-radius:14px;background:var(--surface);box-shadow:var(--shadow)}.metric-card{max-width:520px}.metric-value{margin:0;font-size:42px;font-weight:700;line-height:1.15;letter-spacing:-.03em;overflow-wrap:anywhere}.metric-delta{margin:10px 0 0;color:var(--muted);font-weight:650}.tone-positive .metric-delta{color:var(--positive)}.tone-negative .metric-delta{color:var(--negative)}.tone-warning .metric-delta{color:var(--warning)}.text-content{overflow-wrap:anywhere}.text-content p{margin:0}.table-scroll{max-width:100%;overflow-x:auto}table{width:100%;border-collapse:collapse;font-variant-numeric:tabular-nums}th,td{padding:10px 12px;border-bottom:1px solid var(--border);text-align:left;vertical-align:top;overflow-wrap:anywhere}thead th{color:var(--muted);font-size:12px;letter-spacing:.04em}tbody th{font-weight:600}tbody tr:last-child>th,tbody tr:last-child>td{border-bottom:0}.timeline{display:grid;gap:0;margin:0;padding:0;list-style:none}.timeline>li{display:grid;grid-template-columns:110px 1fr;gap:20px;padding:0 0 24px}.timeline>li:not(:last-child){border-left:2px solid var(--border);padding-left:0}.timeline time{padding-left:14px;color:var(--muted);font-size:13px;font-variant-numeric:tabular-nums}.timeline-body{min-width:0}.timeline-body p{margin:0;color:var(--muted)}.evidence-ref-list{margin:12px 0 0;padding-left:20px;color:var(--muted);font-size:13px}.evidence-grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(230px,1fr));gap:14px}.evidence-card{min-width:0;padding:16px;border:1px solid var(--border);border-radius:10px;background:var(--surface-alt)}.evidence-card blockquote{margin:12px 0;padding-left:12px;border-left:3px solid var(--border);color:var(--muted)}.evidence-card blockquote p{margin:0}.evidence-reference,.evidence-id{font-size:12px;overflow-wrap:anywhere}.evidence-id{margin-bottom:0;color:var(--muted)}details>summary{cursor:pointer;color:var(--muted);font-weight:600}.chart-legend{display:flex;flex-wrap:wrap;gap:10px 20px;margin:0 0 16px;padding:0;list-style:none;color:var(--muted);font-size:13px}.chart-legend li{display:flex;align-items:center;gap:7px}.legend-key{display:inline-block;width:16px;height:8px;border-radius:2px;background:var(--series-color)}.series-1{--series-color:var(--series-1)}.series-2{--series-color:var(--series-2)}.series-3{--series-color:var(--series-3)}.series-4{--series-color:var(--series-4)}.svg-wrap{width:100%;overflow-x:auto}.svg-wrap svg{display:block;width:100%;min-width:600px;height:auto;background:var(--surface)}.grid-line{stroke:var(--grid);stroke-width:1}.zero-line{stroke:var(--border);stroke-width:1}.axis-label,.x-label{fill:var(--muted);font-size:11px;font-variant-numeric:tabular-nums}.bar-mark path{fill:var(--series-color)}.bar-mark:hover{opacity:.82}.zero-mark{stroke:var(--series-color);stroke-width:2}.line-mark{fill:none;stroke:var(--series-color);stroke-width:2;stroke-linecap:round;stroke-linejoin:round}.point-mark{fill:var(--series-color);stroke:var(--surface);stroke-width:2}.point-hit{fill:transparent;stroke:none}.chart-data{margin-top:16px}.chart-data .table-scroll{margin-top:14px}.chart-notice,.axis-notice,.empty-state{color:var(--muted)}.chart-notice{padding:10px 12px;border-left:3px solid var(--series-1);background:var(--surface-alt)}.axis-notice{font-size:12px}.report-footer{padding:0 0 36px;color:var(--muted);font-size:12px}@media(max-width:640px){.canvas-block,.evidence-index{padding:18px}.timeline>li{grid-template-columns:1fr;gap:4px}.report-header{padding-top:28px}.metric-value{font-size:34px}}@media print{body{background:#fff;color:#17212b}.report-header,.canvas-report,.report-footer{width:100%}.canvas-block,.evidence-index{box-shadow:none;break-inside:avoid}.chart-data{display:block}}
"#;

#[cfg(test)]
mod tests {
    use chrono::NaiveDate;

    use super::*;
    use crate::canvas::{
        CANVAS_INITIAL_VERSION, CanvasComparisonRow, CanvasEvidenceKind, CanvasMetricTone,
        CanvasTextFormat, CanvasTimelineEntry, MAX_CANVAS_BLOCKS, MAX_CANVAS_EVIDENCE_REFS,
    };

    fn metadata(version: u64) -> CanvasVersionMetadata {
        CanvasVersionMetadata {
            canvas_id: "canvas-<1>".to_owned(),
            version,
            change_summary: "Created <script>alert('metadata')</script>".to_owned(),
            created_by_run_id: Some("run-\"1\"".to_owned()),
            created_by_call_id: Some("call-&-1".to_owned()),
            created_at: "2026-12-04T12:00:00Z".to_owned(),
        }
    }

    fn evidence() -> crate::canvas::CanvasEvidence {
        crate::canvas::CanvasEvidence {
            id: "evidence-1".to_owned(),
            kind: CanvasEvidenceKind::WikiPage,
            reference: "wiki:opaque<reference>".to_owned(),
            label: "Evidence <label>".to_owned(),
            excerpt: Some("<svg onload=alert(1)> & excerpt".to_owned()),
        }
    }

    #[test]
    fn export_is_self_contained_escaped_and_has_accessible_charts() {
        let series = (1..=6)
            .map(|index| CanvasChartSeries {
                name: format!("Series {index}"),
                values: vec![index as f64, index as f64 + 1.0],
            })
            .collect::<Vec<_>>();
        let document = CanvasDocument::try_new(
            "<script>alert(\"title\")</script>",
            Some("Summary <b>not HTML</b>".to_owned()),
            vec![
                CanvasBlock::Metric {
                    id: "metric".to_owned(),
                    label: "Revenue <total>".to_owned(),
                    value: "$12 & counting".to_owned(),
                    delta: Some("+4%".to_owned()),
                    tone: Some(CanvasMetricTone::Positive),
                },
                CanvasBlock::Comparison {
                    id: "comparison".to_owned(),
                    columns: vec!["Before <b>".to_owned(), "After".to_owned()],
                    rows: vec![CanvasComparisonRow {
                        cells: vec!["1 < 2".to_owned(), "2 > 1".to_owned()],
                    }],
                },
                CanvasBlock::Chart {
                    id: "line".to_owned(),
                    chart_type: CanvasChartType::Line,
                    labels: vec!["Nov <2026>".to_owned(), "Dec & 2026".to_owned()],
                    series: series.clone(),
                },
                CanvasBlock::Chart {
                    id: "bar".to_owned(),
                    chart_type: CanvasChartType::Bar,
                    labels: vec!["A".to_owned(), "B".to_owned()],
                    series: series[..2].to_vec(),
                },
                CanvasBlock::Timeline {
                    id: "timeline".to_owned(),
                    entries: vec![CanvasTimelineEntry {
                        date: NaiveDate::from_ymd_opt(2026, 12, 4).unwrap(),
                        title: "Published <safely>".to_owned(),
                        description: "Description\nwith lines".to_owned(),
                        evidence_ids: vec!["evidence-1".to_owned()],
                    }],
                },
                CanvasBlock::EvidenceGallery {
                    id: "gallery".to_owned(),
                    evidence_ids: vec!["evidence-1".to_owned()],
                },
                CanvasBlock::Text {
                    id: "text".to_owned(),
                    format: CanvasTextFormat::Markdown,
                    text: "# Heading\n<img src=x onerror=\"alert(1)\"> **not raw HTML**".to_owned(),
                },
            ],
            vec![evidence()],
        )
        .unwrap();

        let html = render_canvas_html(&document, &metadata(CANVAS_INITIAL_VERSION)).unwrap();
        assert_eq!(
            html,
            render_canvas_html(&document, &metadata(CANVAS_INITIAL_VERSION)).unwrap()
        );
        assert!(html.starts_with("<!doctype html>"));
        assert!(html.contains("&lt;script&gt;alert(&quot;title&quot;)&lt;/script&gt;"));
        assert!(html.contains("&lt;img src=x onerror=&quot;alert(1)&quot;&gt;"));
        assert!(html.contains("&lt;svg onload=alert(1)&gt; &amp; excerpt"));
        assert!(html.contains("Series 4 through 6 are summed into Other"));
        assert!(html.contains(">Other</li>"));
        assert!(html.contains(">Series 6</th>"));
        assert!(html.contains("Chart data — all original series"));
        assert!(html.contains("role=\"img\""));
        assert!(html.contains("<polyline"));
        assert!(html.contains("<path d="));
        assert!(html.contains("#2a78d6"));
        assert!(html.contains("#3987e5"));
        assert!(html.contains("#eb6834"));
        assert!(html.contains("#d95926"));
        assert!(!html.contains("<script"));
        assert!(!html.contains("<iframe"));
        assert!(!html.contains("<img"));
        assert!(!html.contains("<link"));
        assert!(!html.contains("<a "));
        assert!(!html.contains("href="));
        assert!(!html.contains("srcset="));
        assert!(!html.contains("@import"));
        assert!(!html.contains("url("));
        assert!(!html.contains("onerror=\""));
    }

    #[test]
    fn export_rejects_snapshot_mismatch_and_invalid_programmatic_numbers() {
        let document = CanvasDocument::try_new("Canvas", None, Vec::new(), Vec::new()).unwrap();
        assert_eq!(
            render_canvas_html(&document, &metadata(2)),
            Err(CanvasExportError::SnapshotVersionMismatch {
                document_version: 1,
                metadata_version: 2,
            })
        );

        let mut invalid = CanvasDocument::try_new("Canvas", None, Vec::new(), Vec::new()).unwrap();
        invalid.blocks = vec![CanvasBlock::Chart {
            id: "chart".to_owned(),
            chart_type: CanvasChartType::Line,
            labels: vec!["one".to_owned()],
            series: vec![CanvasChartSeries {
                name: "Bad".to_owned(),
                values: vec![f64::NAN],
            }],
        }];
        assert!(matches!(
            render_canvas_html(&invalid, &metadata(1)),
            Err(CanvasExportError::InvalidDocument(
                CanvasError::NonFiniteChartValue { .. }
            ))
        ));
    }

    #[test]
    fn nonfinite_other_sum_falls_back_to_four_series_with_full_table() {
        let mut series = (1..=4)
            .map(|index| CanvasChartSeries {
                name: format!("Series {index}"),
                values: vec![1.0],
            })
            .collect::<Vec<_>>();
        series.push(CanvasChartSeries {
            name: "Overflowing fifth".to_owned(),
            values: vec![f64::MAX],
        });
        series[3].values[0] = f64::MAX;
        let document = CanvasDocument::try_new(
            "Large values",
            None,
            vec![CanvasBlock::Chart {
                id: "chart".to_owned(),
                chart_type: CanvasChartType::Bar,
                labels: vec!["one".to_owned()],
                series,
            }],
            Vec::new(),
        )
        .unwrap();
        let html = render_canvas_html(&document, &metadata(1)).unwrap();
        assert!(html.contains("an Other sum would not stay finite"));
        assert!(html.contains("Overflowing fifth"));
        assert!(!html.contains(">Other</li>"));
    }

    #[test]
    fn bounded_writer_rejects_the_whole_write_before_crossing_its_limit() {
        let mut writer = BoundedHtml::with_limit(5);
        writer.push_str("12345").unwrap();
        assert_eq!(
            writer.push_str("6"),
            Err(CanvasExportError::OutputTooLarge { max_bytes: 5 })
        );
        assert_eq!(writer.inner, "12345");
        assert_eq!(
            writer.push('x'),
            Err(CanvasExportError::OutputTooLarge { max_bytes: 5 })
        );
        assert_eq!(writer.inner, "12345");
    }

    #[test]
    fn export_limit_is_enforced_during_repeated_evidence_rendering() {
        let mut source = evidence();
        source.id = "e".to_owned();
        source.reference = "wiki:e".to_owned();
        source.excerpt = Some("&".repeat(4_000));
        let blocks = (0..MAX_CANVAS_BLOCKS)
            .map(|index| CanvasBlock::EvidenceGallery {
                id: format!("gallery-{index}"),
                evidence_ids: vec!["e".to_owned(); MAX_CANVAS_EVIDENCE_REFS],
            })
            .collect();
        let document =
            CanvasDocument::try_new("Expanded output", None, blocks, vec![source]).unwrap();

        assert_eq!(
            render_canvas_html(&document, &metadata(1)),
            Err(CanvasExportError::OutputTooLarge {
                max_bytes: MAX_CANVAS_EXPORT_BYTES,
            })
        );
    }
}
