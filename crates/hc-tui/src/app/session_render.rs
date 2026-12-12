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

/// The distinct-launch heading, on every distinct card page. `None` when it
/// cannot be drawn whole.
fn heading_lines(width: usize) -> Option<Vec<String>> {
    wrap_line("Distinct launch — not a resume of these:", width)
}

/// Each unresolved id on its own row(s), escaped and wrapped in full: the
/// heading is drawn once, by the card, not here. `None` rather than a
/// partial id.
fn id_lines(ids: &[String], width: usize) -> Option<Vec<String>> {
    let mut lines = Vec::new();
    for id in ids {
        lines.extend(wrap_line(&format!("  {id:?}"), width)?);
    }
    Some(lines)
}

/// Whether a card body of `size` can draw one line at all.
fn draws_nothing(size: (u16, u16)) -> bool {
    size.0 == 0 || size.1 == 0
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
        let Some(geom) = self.session_card(buf, height, "Create one shell?") else {
            review.mark_drawn(false);
            return None;
        };
        let style = text_style(&self.shell.palette);
        let label = self.endpoint_label(&review.target.endpoint);
        let core = review.core_id().to_owned();
        let cwd = review.cwd().unwrap_or("Core default").to_owned();
        let placement = review.placement().label();
        let mut fields: Vec<(&str, &str)> = vec![
            ("Target", label.as_str()),
            ("Core", core.as_str()),
            ("Directory", cwd.as_str()),
            ("Placement", placement),
        ];
        if let Some(anchor) = review.anchor.as_ref().map(|anchor| anchor.address()) {
            fields.push(("Current pane", anchor));
        }
        let name = review.name();
        if !name.is_empty() {
            fields.push(("Name", name));
        }
        if review.distinct() {
            fields.push(("Launch", "Distinct (not a resume)"));
        }
        let body = card_body(geom);
        let geometry = (body.width, body.height);
        let width = usize::from(geometry.0);
        let room = usize::from(geometry.1);
        let Some(fixed) = field_lines(&fields, width) else {
            review.mark_drawn(false);
            return Some(self.refuse_review(buf, geom, review));
        };
        if !review.distinct() {
            // No unresolved attempt: the ordinary confirmation, no paging.
            let fits = fixed.len() <= room;
            review.prepare(self, geometry, 1);
            review.mark_drawn(fits);
            if fits {
                write_lines(buf, body, &fixed, style);
            }
            if !fits {
                self.resize_hint(buf, geom);
            }
            let primary = fits.then_some("y create");
            return Some(self.session_buttons(buf, geom, primary));
        }
        // Every distinct card draws the heading, and a paged one adds a
        // footer, so both are reserved before any id is measured on it.
        let heading = if draws_nothing(geometry) {
            None
        } else {
            heading_lines(width)
        };
        // A body too small for even the heading cannot draw an id in full,
        // and anything unreadable there might conceal part of one: the card
        // confirms nothing and starts its pages over.
        let Some(heading) = heading else {
            review.prepare(self, geometry, 0);
            return Some(self.refuse_review(buf, geom, review));
        };
        let available = room.saturating_sub(fixed.len() + heading.len() + 1);
        let Some(per_id) = review
            .ids()
            .iter()
            .map(|id| id_lines(std::slice::from_ref(id), width))
            .try_fold(1usize, |widest, lines| Some(widest.max(lines?.len())))
        else {
            review.mark_drawn(false);
            return Some(self.refuse_review(buf, geom, review));
        };
        // Measured from this frame only: the same body keeps the pages the
        // operator already read, a different one starts over.
        review.prepare(self, geometry, available / per_id.max(1));
        let (start, end, paged) = review.page_bounds();
        let Some(ids) = id_lines(&review.ids()[start..end], width) else {
            review.mark_drawn(false);
            return Some(self.refuse_review(buf, geom, review));
        };
        let mut laid = fixed;
        // The heading is on every distinct card, one page or many: only the
        // page footer depends on there being more than one page.
        laid.extend(heading);
        laid.extend(ids);
        let footer = paged.then(|| {
            let (page, pages) = review.page_summary();
            format!("Page {page}/{pages} · ←/→ turn")
        });
        let fits = laid.len() + usize::from(footer.is_some()) <= room;
        if fits {
            write_lines(buf, body, &laid, style);
            if let Some(footer) = footer.as_deref() {
                text_row(buf, geom.inner, geom.inner.height - 2, footer, style);
            }
        } else {
            self.resize_hint(buf, geom);
        }
        review.mark_drawn(fits);
        let primary = if fits { review.primary() } else { None };
        Some(self.session_buttons(buf, geom, primary))
    }

    fn resize_hint(&self, buf: &mut Buffer, geom: PopupGeometry) {
        text_row(
            buf,
            geom.inner,
            geom.inner.height - 2,
            "Resize to see every detail and id",
            text_style(&self.shell.palette).fg(self.shell.palette.red),
        );
    }

    /// The card that cannot draw a value or id whole: it asks for a resize
    /// and offers no confirmation at all.
    fn refuse_review(
        &self,
        buf: &mut Buffer,
        geom: PopupGeometry,
        review: &SessionReview,
    ) -> DialogRender {
        review.mark_drawn(false);
        self.resize_hint(buf, geom);
        self.session_buttons(buf, geom, None)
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
