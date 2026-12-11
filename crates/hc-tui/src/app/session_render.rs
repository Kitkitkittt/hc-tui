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

fn write_fields(
    buf: &mut Buffer,
    body: Rect,
    rows: &[(&str, &str)],
    style: Style,
) -> bool {
    let mut y = 0;
    for (label, value) in rows {
        // Escape instead of stripping: the reviewed value must not look like a different path or ID.
        let line = format!("{label}: {value:?}");
        let mut column = 0;
        let mut left = 0;
        let width = usize::from(body.width);
        for (i, glyph) in line.grapheme_indices(true) {
            let cells = glyph.width();
            if cells > width {
                return false;
            }
            if column + cells > width {
                if y == body.height {
                    return false;
                }
                text_row(buf, body, y, &line[left..i], style);
                y += 1;
                left = i;
                column = 0;
            }
            column += cells;
        }
        if y == body.height {
            return false;
        }
        text_row(buf, body, y, &line[left..], style);
        y += 1;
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
        let buttons = row(geom.inner, &[15, 12], 1, geom.inner.height - 1);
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
            if detail.is_some() { style.fg(p.red) } else { style },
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
        let creation = &review.creation;
        let target = self.endpoint_label(&review.target.endpoint);
        let cwd = creation.params.cwd.as_deref().unwrap_or("Core default");
        let name = review.name();
        let place = review.placement.label();
        let mut fields = vec![
            ("Target", target.as_str()),
            ("Core", review.target.core_id.as_str()),
            ("Directory", cwd),
            ("Placement", place),
        ];
        if let Some(anchor) = &review.anchor {
            fields.push(("Current pane", anchor.address()));
        }
        if !name.is_empty() {
            fields.push(("Name", name));
        }
        let fits = self.render_session_fields(buf, geom, &fields);
        Some(self.session_buttons(buf, geom, fits.then_some("y create")))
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
        let inner = geom.inner;
        let body = Rect::new(inner.x, inner.y + 1, inner.width, inner.height - 3);
        let style = text_style(&self.shell.palette);
        let fits = write_fields(buf, body, fields, style);
        if !fits {
            text_row(
                buf,
                inner,
                inner.height - 2,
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
