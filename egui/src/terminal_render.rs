//! Paint terminal rows in color runs, keeping glyph shapes and layout work small.
use super::{appearance::Colors, line_highlights, theme, Session};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::Flags;
use eframe::egui::{self, Color32, FontId, Pos2, Rect, Vec2};
use regex::Regex;

pub struct Paint<'a> {
    pub origin: Pos2,
    pub colors: Colors,
    pub font: FontId,
    pub cell: Vec2,
    pub selection: Option<(Point, Point)>,
    pub hover: Option<(Point, Point)>,
    pub rules: &'a [(String, [u8; 3], bool)],
    pub search: &'a str,
    pub search_case: bool,
    pub search_regex: bool,
    pub search_active_line: Option<i32>,
}

/// A compiled terminal search query. Build it once per frame or scan, never per
/// line: compiling a regex for each of thousands of history rows stalls the UI.
pub enum SearchMatcher {
    Empty,
    Plain { query: String, case_sensitive: bool },
    Regex(Regex),
}

impl SearchMatcher {
    pub fn new(query: &str, case_sensitive: bool, use_regex: bool) -> Self {
        if query.is_empty() {
            return Self::Empty;
        }
        if use_regex {
            let pattern = if case_sensitive {
                query.to_string()
            } else {
                format!("(?i){query}")
            };
            return match Regex::new(&pattern) {
                Ok(re) => Self::Regex(re),
                Err(_) => Self::Empty,
            };
        }
        Self::Plain {
            query: if case_sensitive {
                query.to_string()
            } else {
                query.to_lowercase()
            },
            case_sensitive,
        }
    }

    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    /// Character-column spans `(start, end_inclusive)` of every match.
    pub fn spans(&self, text: &str) -> Vec<(usize, usize)> {
        let char_span = |hay: &str, byte_start: usize, byte_end: usize| {
            let start = hay[..byte_start].chars().count();
            let len = hay[byte_start..byte_end].chars().count();
            (start, start + len.saturating_sub(1))
        };
        match self {
            Self::Empty => Vec::new(),
            Self::Regex(re) => re
                .find_iter(text)
                .filter(|m| m.end() > m.start())
                .map(|m| char_span(text, m.start(), m.end()))
                .collect(),
            Self::Plain {
                query,
                case_sensitive,
            } => {
                let hay = if *case_sensitive {
                    std::borrow::Cow::Borrowed(text)
                } else {
                    std::borrow::Cow::Owned(text.to_lowercase())
                };
                hay.match_indices(query.as_str())
                    .map(|(start, matched)| char_span(&hay, start, start + matched.len()))
                    .collect()
            }
        }
    }
}

fn text_run(
    painter: &egui::Painter,
    run: &mut String,
    start: usize,
    y: f32,
    opts: &Paint<'_>,
    color: Color32,
) {
    let text = run.trim_end_matches(' ');
    if !text.is_empty() {
        painter.text(
            Pos2::new(opts.origin.x + start as f32 * opts.cell.x, y),
            egui::Align2::LEFT_TOP,
            text,
            opts.font.clone(),
            color,
        );
    }
    run.clear();
}

#[cfg(test)]
pub fn paint(ui: &egui::Ui, session: &Session, opts: Paint<'_>) {
    paint_ex(ui, session, opts, false);
}

pub fn paint_ex(ui: &egui::Ui, session: &Session, opts: Paint<'_>, smart_cli: bool) {
    let viewport = Rect::from_min_size(
        opts.origin,
        Vec2::new(
            session.cols as f32 * opts.cell.x,
            session.rows as f32 * opts.cell.y,
        ),
    );
    let painter = ui.painter_at(viewport);
    let theme = theme();
    let content = session.term.renderable_content();
    let offset = content.display_offset as i32;
    let cursor = content.cursor.point;
    // Include the preceding history row as it slides into the viewport.
    let first_line = (-offset - 1).max(-(session.term.history_size() as i32));
    let mut cells = session
        .term
        .grid()
        .iter_from(Point::new(Line(first_line - 1), Column(session.cols - 1)))
        .take_while(|c| c.point.line.0 + offset < session.rows as i32)
        .peekable();
    let mut row = Vec::with_capacity(session.cols);
    let mut run = String::with_capacity(session.cols);
    let matcher = SearchMatcher::new(opts.search, opts.search_case, opts.search_regex);
    while let Some(first) = cells.next() {
        row.clear();
        let line = first.point.line;
        row.push((first.point, first.cell));
        while cells.peek().is_some_and(|c| c.point.line == line) {
            let c = cells.next().unwrap();
            row.push((c.point, c.cell));
        }
        let screen_row = line.0 + offset;
        if screen_row < -1 || screen_row >= session.rows as i32 {
            continue;
        }
        let y = opts.origin.y + screen_row as f32 * opts.cell.y + session.scroll_pixels;
        if y + opts.cell.y <= viewport.top() || y >= viewport.bottom() {
            continue;
        }
        let text: String = row.iter().map(|(_, c)| c.c).collect();
        let mut marks = if smart_cli {
            crate::cli_intel::smart_cli_highlights(&text, &theme)
        } else {
            Vec::new()
        };
        marks.extend(line_highlights(&text, opts.rules));
        let search_spans = matcher.spans(&text);
        let is_active_search_line = opts.search_active_line == Some(line.0);
        for &(start, end) in &search_spans {
            marks.push((
                start,
                end,
                if is_active_search_line {
                    theme.bg
                } else {
                    theme.warn
                },
            ));
        }
        let mut foreground = Color32::TRANSPARENT;
        let mut run_start = 0;
        for (point, cell) in &row {
            let col = point.column.0;
            if col >= session.cols {
                break;
            }
            let selected = opts.selection.is_some_and(|(a, b)| {
                (point.line.0, col) >= (a.line.0, a.column.0)
                    && (point.line.0, col) <= (b.line.0, b.column.0)
            });
            let hovered = opts.hover.is_some_and(|(a, b)| {
                (point.line.0, col) >= (a.line.0, a.column.0)
                    && (point.line.0, col) <= (b.line.0, b.column.0)
            });
            let in_search = search_spans
                .iter()
                .any(|&(start, end)| col >= start && col <= end);
            let inverse = cell.flags.contains(Flags::INVERSE);
            let background = if selected {
                Color32::from_rgb(0x2F, 0x3E, 0x52)
            } else if in_search && is_active_search_line {
                theme.accent
            } else if in_search {
                Color32::from_rgba_unmultiplied(theme.warn.r(), theme.warn.g(), theme.warn.b(), 58)
            } else if hovered {
                let a = theme.accent;
                Color32::from_rgba_unmultiplied(a.r(), a.g(), a.b(), 46)
            } else if inverse {
                opts.colors.resolve(cell.fg, false)
            } else {
                opts.colors.resolve(cell.bg, true)
            };
            if background != opts.colors.background {
                painter.rect_filled(
                    Rect::from_min_size(
                        Pos2::new(opts.origin.x + col as f32 * opts.cell.x, y),
                        opts.cell,
                    ),
                    0.0,
                    background,
                );
            }
            // Reverse video (SGR 7) is how ncurses draws the selected row in
            // ncdu/htop/mc. Ignoring it makes the cursor look frozen even when
            // the keys are delivered correctly.
            let mut color = if inverse && !selected && !hovered && !in_search {
                opts.colors.resolve(cell.bg, true)
            } else {
                opts.colors.resolve(cell.fg, false)
            };
            for (start, end, highlight) in marks.iter().rev() {
                if col >= *start && col <= *end {
                    color = *highlight;
                    break;
                }
            }
            color = opts.colors.dim(color);
            let underlined = cell.flags.intersects(Flags::ALL_UNDERLINES);
            let wide = cell.flags.intersects(
                Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER,
            );
            if color != foreground || wide {
                text_run(&painter, &mut run, run_start, y, &opts, foreground);
                run_start = col;
                foreground = color;
            }
            if underlined {
                let x = opts.origin.x + col as f32 * opts.cell.x;
                painter.line_segment(
                    [
                        egui::Pos2::new(x, y + opts.cell.y - 1.0),
                        egui::Pos2::new(x + opts.cell.x, y + opts.cell.y - 1.0),
                    ],
                    egui::Stroke::new(1.0, color),
                );
            }
            if wide {
                if cell.flags.contains(Flags::WIDE_CHAR) {
                    painter.text(
                        Pos2::new(opts.origin.x + col as f32 * opts.cell.x, y),
                        egui::Align2::LEFT_TOP,
                        cell.c,
                        opts.font.clone(),
                        color,
                    );
                }
                run_start = col + 1;
            } else {
                run.push(if cell.c == '\0' { ' ' } else { cell.c });
            }
        }
        text_run(&painter, &mut run, run_start, y, &opts, foreground);
    }
    if offset == 0 && session.scroll_pixels == 0.0 {
        painter.rect_filled(
            Rect::from_min_size(
                Pos2::new(
                    opts.origin.x + cursor.column.0 as f32 * opts.cell.x,
                    opts.origin.y + cursor.line.0 as f32 * opts.cell.y,
                ),
                opts.cell,
            ),
            0.0,
            {
                let c = theme.accent;
                Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 120)
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::SearchMatcher;

    #[test]
    fn matcher_handles_case_regex_and_invalid_patterns() {
        let text = "BGP peer 10.0.0.1 bgp";
        assert_eq!(
            SearchMatcher::new("bgp", false, false).spans(text),
            vec![(0, 2), (18, 20)]
        );
        assert_eq!(
            SearchMatcher::new("bgp", true, false).spans(text),
            vec![(18, 20)]
        );
        assert_eq!(
            SearchMatcher::new(r"10\.0\.0\.\d", false, true).spans(text),
            vec![(9, 16)]
        );
        assert!(SearchMatcher::new("(", false, true).is_empty());
        assert!(SearchMatcher::new("", false, false).spans(text).is_empty());
    }
}
