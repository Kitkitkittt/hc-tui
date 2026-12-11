//! Native session cards use the existing dialog frame, palette and text editor.
use ratatui::{buffer::Buffer, layout::Rect, style::Style};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::chrome::{
    dialogs::{DialogRender, button, contrast, row},
    palette::Palette,
    popup_frame::{self, PopupChrome, PopupGeometry},
    render::put_text,
    text_editor::{self, TextEditor},
};

use super::{
    App,
    session_draft::{Field, SessionDraft, SessionReview},
    session_manager::SessionInspect,
};

fn text_style(palette: &Palette) -> Style {
    Style::default()
        .fg(palette.text)
        .bg(popup_frame::overlay_bg(palette))
}

fn text_row(buf: &mut Buffer, inner: Rect, offset: u16, text: &str, style: Style) {
    if offset < inner.height {
        put_text(buf, inner.x, inner.y + offset, inner.width, text, style);
    }
}

/// Wrap one line to `width` cells without dropping a grapheme; `None` when a
/// single grapheme cannot fit.
fn wrap_line(line: &str, width: usize) -> Option<Vec<String>> {
    if width == 0 {
        return None;
    }
    let mut lines = Vec::new();
    let (mut left, mut column) = (0, 0);
    for (i, glyph) in line.grapheme_indices(true) {
        let cells = glyph.width();
        if cells > width {
            return None;
        }
        if column + cells > width {
            lines.push(line[left..i].to_owned());
            (left, column) = (i, 0);
        }
        column += cells;
    }
    lines.push(line[left..].to_owned());
    Some(lines)
}

/// Each row as `label: value`, escaped and wrapped: the reviewed value must
/// not look like a different path or ID.
fn field_lines(rows: &[(&str, &str)], width: usize) -> Option<Vec<String>> {
    let mut lines = Vec::new();
    for (label, value) in rows {
        lines.extend(wrap_line(&format!("{label}: {value:?}"), width)?);
    }
    Some(lines)
}

/// The distinct-launch heading and every unresolved id, one row each, in
/// full. `None` rather than a partial list.
fn id_lines(ids: &[String], width: usize) -> Option<Vec<String>> {
    if ids.is_empty() {
        return Some(Vec::new());
    }
    let mut lines = wrap_line("Distinct launch — not a resume of these:", width)?;
    for id in ids {
        lines.extend(wrap_line(&format!("  {id:?}"), width)?);
    }
    Some(lines)
}

/// The card's text body: below the title row, above the two hint/button rows.
fn card_body(geom: PopupGeometry) -> Rect {
    let inner = geom.inner;
    Rect::new(inner.x, inner.y + 1, inner.width, inner.height - 3)
}

/// Draw pre-wrapped lines only when the body holds every one of them: a card
/// that cannot show them all enables no confirmation.
fn write_lines(buf: &mut Buffer, body: Rect, lines: &[String], style: Style) -> bool {
    if lines.len() > usize::from(body.height) {
        return false;
    }
    for (y, line) in lines.iter().enumerate() {
        text_row(buf, body, y as u16, line, style);
    }
    true
}

impl App {
    fn session_card(&self, buf: &mut Buffer, height: u16, title: &str) -> Option<PopupGeometry> {
        let p = &self.shell.palette;
        let host = buf.area;
        let geom = popup_frame::open_centered(
            buf,
            host,
            62,
            height,
            32,
            11,
            p.accent,
            PopupChrome::Standard,
            p,
            self.shell.popup_shadow,
        );
        if let Some(geom) = geom {
            text_row(buf, geom.inner, 0, title, text_style(p).fg(p.accent));
        } else {
            text_row(buf, host, 0, "Resize to view · Esc back", text_style(p));
        }
        geom
    }

    fn session_buttons(
        &self,
        buf: &mut Buffer,
        geom: PopupGeometry,
        primary: Option<&str>,
    ) -> DialogRender {
        let p = &self.shell.palette;
        // The widest label is the distinct confirmation; the card is wide
        // enough to show it whole beside Esc.
        let buttons = row(geom.inner, &[24, 12], 1, geom.inner.height - 1);
        let mut hits = DialogRender {
            area: geom.outer,
            cancel: buttons[1],
            ..Default::default()
        };
        if let Some(text) = primary {
            hits.primary = buttons[0];
            button(
                buf,
                hits.primary,
                text,
                text_style(p).fg(contrast(p)).bg(p.accent),
            );
        }
        button(
            buf,
            hits.cancel,
            "Esc back",
            text_style(p).bg(p.elevation().raised_on_overlay),
        );
        hits
    }

    pub(super) fn render_session_draft(
        &self,
        buf: &mut Buffer,
        draft: &SessionDraft,
    ) -> Option<DialogRender> {
        let geom = self.session_card(buf, 10, "New session")?;
        let p = &self.shell.palette;
        let style = text_style(p);
        let area = geom.inner;
        let target = self.endpoint_label(&draft.target().endpoint);
        let target = crate::sidebar::clean(&target);
        let mut cursor = None;
        for (index, field) in Field::ALL.into_iter().enumerate() {
            let focused = draft.field == index;
            let y = area.y + index as u16 + 1;
            let label_style = if focused { style.fg(p.accent) } else { style };
            put_text(
                buf,
                area.x,
                y,
                Field::LABEL_WIDTH,
                field.label(),
                label_style,
            );
            let value = Rect::new(
                area.x + Field::LABEL_WIDTH,
                y,
                area.width.saturating_sub(Field::LABEL_WIDTH),
                1,
            );
            match field {
                Field::Program => {
                    put_text(buf, value.x, y, value.width, draft.program(), label_style);
                }
                Field::Target => {
                    put_text(buf, value.x, y, value.width, &target, label_style);
                }
                Field::Placement => {
                    put_text(
                        buf,
                        value.x,
                        y,
                        value.width,
                        draft.placement().label(),
                        label_style,
                    );
                }
                Field::Cwd | Field::Name => {
                    let (editor, empty) = match field {
                        Field::Cwd => (&draft.cwd, "Core default"),
                        _ => (&draft.name, "Automatic"),
                    };
                    let field_style = style.bg(p.elevation().raised_on_overlay);
                    if focused {
                        cursor = text_editor::render(buf, value, editor, field_style);
                    } else {
                        paint_field(buf, value, editor, empty, field_style);
                    }
                }
            }
        }
        let detail = draft.error.as_deref();
        text_row(
            buf,
            area,
            area.height - 3,
            detail.unwrap_or("Tab field · ←/→ choice"),
            if detail.is_some() {
                style.fg(p.red)
            } else {
                style
            },
        );
        let mut hits = self.session_buttons(buf, geom, Some("Enter review"));
        hits.cursor = cursor;
        Some(hits)
    }

    pub(super) fn render_session_review(
        &self,
        buf: &mut Buffer,
        review: &SessionReview,
    ) -> Option<DialogRender> {
        let height = buf.area.height.saturating_sub(4).min(18);
        let geom = self.session_card(buf, height, "Create one shell?")?;
        let label = self.endpoint_label(&review.target.endpoint);
        let core = review.core_id().to_owned();
        let cwd = review.cwd().unwrap_or("Core default").to_owned();
        let placement = review.placement().label();
        let ids = review.ids();
        let mut fields: Vec<(&str, &str)> = vec![
            ("Target", label.as_str()),
            ("Core", core.as_str()),
            ("Directory", cwd.as_str()),
            ("Placement", placement),
        ];
        let anchor = review.anchor.as_ref().map(|anchor| anchor.address());
        if let Some(anchor) = anchor {
            fields.push(("Current pane", anchor));
        }
        let name = review.name();
        if !name.is_empty() {
            fields.push(("Name", name));
        }
        // A launch under unresolved attempts is labelled as intentionally
        // distinct; every id it acknowledges follows the fields in full.
        if review.distinct() {
            fields.push(("Launch", "Distinct (not a resume)"));
        }
        let rows: Vec<(&str, &str)> = fields;
        // empty-set card keeps the ordinary `y create`.
        let body = card_body(geom);
        let width = usize::from(body.width);
        let style = text_style(&self.shell.palette);
        let fits = match (field_lines(&rows, width), id_lines(ids, width)) {
            (Some(mut lines), Some(ids)) => {
                lines.extend(ids);
                write_lines(buf, body, &lines, style)
            }
            _ => false,
        };
        if !fits {
            text_row(
                buf,
                geom.inner,
                geom.inner.height - 2,
                "Resize to see every detail and id",
                style.fg(self.shell.palette.red),
            );
        }
        let primary = fits.then_some(if ids.is_empty() {
            "y create"
        } else {
            "y create distinct"
        });
        Some(self.session_buttons(buf, geom, primary))
    }

    pub(super) fn render_session_inspect(
        &self,
        buf: &mut Buffer,
        inspect: &SessionInspect,
    ) -> Option<DialogRender> {
        let height = buf.area.height.saturating_sub(4).min(18);
        let geom = self.session_card(buf, height, "Session identity")?;
        let target = self.endpoint_label(&inspect.target.endpoint);
        let facts = format!("{} · {}", inspect.created_ms, inspect.pid);
        let attached = self.managed_session_is_attached(inspect);
        let availability = if attached {
            "Already attached to this terminal"
        } else {
            "Exact resume unavailable: Core cannot guard the selected incarnation"
        };
        let fits = self.render_session_fields(
            buf,
            geom,
            &[
                ("Target", &target),
                ("Core", &inspect.target.core_id),
                ("Address", &inspect.address),
                ("Created ms / PID", &facts),
                ("Directory", &inspect.cwd),
                ("Resume", availability),
            ],
        );
        Some(self.session_buttons(buf, geom, (fits && attached).then_some("Enter return")))
    }

    fn render_session_fields(
        &self,
        buf: &mut Buffer,
        geom: PopupGeometry,
        fields: &[(&str, &str)],
    ) -> bool {
        let style = text_style(&self.shell.palette);
        let body = card_body(geom);
        let fits = field_lines(fields, usize::from(body.width))
            .is_some_and(|lines| write_lines(buf, body, &lines, style));
        if !fits {
            text_row(
                buf,
                geom.inner,
                geom.inner.height - 2,
                "Resize to see all details",
                style.fg(self.shell.palette.red),
            );
        }
        fits
    }
}

fn paint_field(buf: &mut Buffer, area: Rect, editor: &TextEditor, empty: &str, style: Style) {
    buf.set_style(area, style);
    let text = if editor.is_empty() {
        empty
    } else {
        editor.as_str()
    };
    put_text(buf, area.x, area.y, area.width, text, style);
}
