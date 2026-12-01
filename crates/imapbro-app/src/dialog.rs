//! The one look of every screen drawn over the window: the frame with its
//! header and footer, and the pieces forms inside it are made of.
//!
//! The screens stay the app's own drawing, not gpui-kit's `Dialog`: a script
//! has to be able to click them, and the web view must stay hidden under
//! them (`MainView::shows_page`).

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _};
use gpui_kit::{
    AnyElement, App, ClickEvent, Div, ElementId, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, RenderOnce, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Window, div, hsla, px,
};

use crate::driver::{self, Spot as _};
use crate::i18n::t;

/// How wide a screen is. There are three widths and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Width {
    /// A question.
    S,
    /// A form, or settings.
    M,
    /// Two panes, or a table.
    L,
}

impl Width {
    fn pixels(self) -> f32 {
        match self {
            Self::S => 480.,
            Self::M => 640.,
            Self::L => 920.,
        }
    }
}

/// What dims the window behind a screen.
pub fn scrim() -> Hsla {
    hsla(0., 0., 0., 0.6)
}

/// How much lighter than the window a screen is on a dark theme, where a
/// shadow does not show and the scrim alone leaves the two alike.
const LIFT: f32 = 0.07;

/// The colour of a screen's card. On a light theme it is the window's own;
/// on a dark one it is a step lighter, so the card stands off the window.
pub fn surface(cx: &App) -> Hsla {
    let mut colour = cx.theme().background;
    if cx.theme().mode.is_dark() {
        colour.l = (colour.l + LIFT).min(1.);
    }
    colour
}

/// The line around a card and between its parts; on a dark theme lighter
/// than the theme's, for the same reason.
pub fn edge(cx: &App) -> Hsla {
    let mut colour = cx.theme().border;
    if cx.theme().mode.is_dark() {
        colour.l = (colour.l + LIFT).min(1.);
    }
    colour
}

/// The room around what a body holds.
pub const PADDING: f32 = 20.;

type Click = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// A screen over the window: scrim, card, header, body and, where there is
/// something to do, a footer with the actions.
#[derive(IntoElement)]
pub struct Frame {
    id: &'static str,
    width: Width,
    icon: IconName,
    title: SharedString,
    on_close: Option<Click>,
    close_disabled: bool,
    under_header: Option<AnyElement>,
    body: Option<AnyElement>,
    padded: bool,
    height: Option<f32>,
    note: Option<SharedString>,
    actions: Vec<AnyElement>,
}

/// A screen `width` wide, named by `title` beside `icon`, which is the icon
/// of the button that opens it.
pub fn frame(
    id: &'static str,
    width: Width,
    icon: IconName,
    title: impl Into<SharedString>,
) -> Frame {
    Frame {
        id,
        width,
        icon,
        title: title.into(),
        on_close: None,
        close_disabled: false,
        under_header: None,
        body: None,
        padded: true,
        height: None,
        note: None,
        actions: Vec::new(),
    }
}

impl Frame {
    /// What the cross in the header does.
    pub fn on_close(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_close = Some(Box::new(handler));
        self
    }

    /// While something runs that must not be left half done.
    pub fn close_disabled(mut self, disabled: bool) -> Self {
        self.close_disabled = disabled;
        self
    }

    /// Something between the header and the body that does not scroll, such
    /// as tabs.
    pub fn under_header(mut self, element: impl IntoElement) -> Self {
        self.under_header = Some(element.into_any_element());
        self
    }

    pub fn body(mut self, body: impl IntoElement) -> Self {
        self.body = Some(body.into_any_element());
        self
    }

    /// A body that lays out its own panes gets no padding and does not
    /// scroll as a whole.
    pub fn panes(mut self, body: impl IntoElement) -> Self {
        self.body = Some(body.into_any_element());
        self.padded = false;
        self
    }

    /// A fixed height, for a screen whose panes need one. The others are as
    /// tall as what they hold.
    pub fn height(mut self, height: f32) -> Self {
        self.height = Some(height);
        self
    }

    /// One muted line at the left of the footer.
    pub fn note(mut self, note: impl Into<SharedString>) -> Self {
        self.note = Some(note.into());
        self
    }

    /// A button of the footer. The main one goes last.
    pub fn action(mut self, button: impl IntoElement) -> Self {
        self.actions.push(button.into_any_element());
        self
    }
}

impl RenderOnce for Frame {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let border = edge(cx);
        driver::say("dialog", &self.title);
        if let Some(note) = &self.note {
            driver::say("footer", note);
        }
        let mut header = div()
            .flex_none()
            .h(px(56.))
            .px(px(PADDING))
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex_none()
                    .size(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(8.))
                    .bg(cx.theme().list_active)
                    .child(Icon::new(self.icon).small().text_color(cx.theme().primary)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.title),
            );
        if let Some(on_close) = self.on_close {
            header = header.child(driver::named(
                "dialog-close",
                Button::new(SharedString::from(format!("{}-close", self.id)))
                    .ghost()
                    .icon(Icon::new(IconName::X))
                    .tooltip(t!("Close"))
                    .disabled(self.close_disabled)
                    .on_click(on_close),
            ));
        }
        if self.under_header.is_none() {
            header = header.border_b_1().border_color(border);
        }

        let mut card = div()
            .w(px(self.width.pixels()))
            .max_w_full()
            .max_h_full()
            .flex()
            .flex_col()
            .rounded(px(12.))
            .border_1()
            .border_color(border)
            .bg(surface(cx))
            .shadow_2xl()
            .overflow_hidden()
            .child(header)
            .children(self.under_header);
        if let Some(height) = self.height {
            card = card.h(px(height));
        }
        if let Some(body) = self.body {
            card = card.child(if self.padded {
                // As tall as the content, until the window is; then the body
                // scrolls and header and footer stay.
                // The scrolled element is a flex item that may shrink but
                // not grow: a height in per cent would mean nothing in a
                // card whose own height follows the content.
                let holder = div().min_h_0().flex().flex_col();
                let holder = if self.height.is_some() {
                    holder.flex_1()
                } else {
                    holder
                };
                holder
                    .child(
                        div()
                            .id(SharedString::from(format!("{}-body", self.id)))
                            .w_full()
                            .min_h_0()
                            .flex_shrink(1.)
                            .p(px(PADDING))
                            .child(body)
                            .overflow_y_scrollbar(),
                    )
                    .into_any_element()
            } else {
                div().flex_1().min_h_0().child(body).into_any_element()
            });
        }
        if !self.actions.is_empty() || self.note.is_some() {
            card = card.child(
                div()
                    .flex_none()
                    .h(px(60.))
                    .px(px(PADDING))
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_t_1()
                    .border_color(border)
                    .bg(cx.theme().secondary.opacity(0.4))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .children(self.note),
                    )
                    .children(self.actions),
            );
        }

        div()
            .id(self.id)
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .p_4()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(scrim())
            .child(card)
    }
}

/// A body's sections, one under another.
pub fn sections() -> Div {
    div().flex().flex_col().gap(px(20.))
}

/// A part of a body under a title of its own. Its rows are added as
/// children.
pub fn section(title: impl Into<SharedString>) -> Div {
    div().flex().flex_col().gap_2().child(section_title(title))
}

/// The title of a section, for a section that lays out its own title row.
pub fn section_title(title: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(title.into())
}

/// Text that explains the control or the section it stands under.
pub fn hint(text: impl Into<SharedString>, cx: &App) -> Div {
    let text = text.into();
    driver::say("hint", &text);
    div()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(text)
}

/// How wide the labels of a form are.
const LABEL_WIDTH: f32 = 132.;

/// A row of a form: what is asked at the left, the control at the right.
/// A hint for the control is added to the row's right side with
/// [`field_hint`].
pub fn field(label: impl Into<SharedString>, control: impl IntoElement) -> Div {
    let label = label.into();
    let name = format!("field:{label}");
    div()
        .flex()
        .items_start()
        .gap_3()
        .child(
            div()
                .w(px(LABEL_WIDTH))
                .flex_none()
                .min_h(px(32.))
                .flex()
                .items_center()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .child(label),
        )
        .child(div().flex_1().min_w_0().child(control).spot(name))
}

/// A row of a form whose control has a hint under it.
pub fn field_with_hint(
    label: impl Into<SharedString>,
    control: impl IntoElement,
    text: impl Into<SharedString>,
    cx: &App,
) -> Div {
    field(
        label,
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(control)
            .child(hint(text, cx)),
    )
}

/// Text that explains the whole form, in a tinted box at the top of it.
pub fn note(text: impl Into<SharedString>, cx: &App) -> Div {
    let text = text.into();
    driver::say("note", &text);
    div()
        .p_3()
        .flex()
        .items_start()
        .gap_2()
        .rounded(px(8.))
        .bg(cx.theme().list_active)
        .text_sm()
        .child(
            div().flex_none().pt(px(2.)).child(
                Icon::new(IconName::Info)
                    .small()
                    .text_color(cx.theme().primary),
            ),
        )
        .child(div().flex_1().min_w_0().child(text))
}

/// A choice between a few short options, as one control: the chosen one
/// stands out of a shared track. `on_pick` is told which was clicked.
pub fn segmented(
    id: &'static str,
    options: impl IntoIterator<Item = (SharedString, bool)>,
    on_pick: impl Fn(usize, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Div {
    let on_pick = std::rc::Rc::new(on_pick);
    let mut track = div()
        .flex_none()
        .h(px(32.))
        .p(px(3.))
        .flex()
        .items_center()
        .gap(px(2.))
        .rounded(px(8.))
        .bg(cx.theme().secondary)
        .text_sm();
    for (index, (label, chosen)) in options.into_iter().enumerate() {
        let on_pick = on_pick.clone();
        let segment = div()
            .id(ElementId::NamedInteger(id.into(), index as u64))
            .h_full()
            .px_3()
            .min_w_0()
            .flex()
            .items_center()
            .rounded(px(6.))
            .cursor_pointer()
            .spot(format!("{id}:{label}"))
            .child(div().truncate().child(label.clone()))
            .on_click(move |_, window, cx| on_pick(index, window, cx));
        if chosen {
            driver::say(id, &label);
        }
        track = track.child(if chosen {
            segment
                .bg(cx.theme().background)
                .shadow_sm()
                .font_weight(FontWeight::MEDIUM)
        } else {
            segment.text_color(cx.theme().muted_foreground)
        });
    }
    track
}

/// One of a few options that each need a line of explanation: a box with a
/// radio mark, a title and a description. The caller adds `on_click`.
pub fn radio_card(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    chosen: bool,
    cx: &App,
) -> Stateful<Div> {
    let accent = cx.theme().primary;
    let mark = div()
        .flex_none()
        .mt(px(2.))
        .size(px(16.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_1()
        .border_color(if chosen {
            accent
        } else {
            cx.theme().muted_foreground.opacity(0.6)
        })
        .children(chosen.then(|| div().size(px(8.)).rounded_full().bg(accent)));
    let title = title.into();
    if chosen {
        driver::say("chosen", &title);
    }
    let card = div()
        .id(id)
        .flex_1()
        .min_w_0()
        .p_3()
        .flex()
        .items_start()
        .gap_3()
        .rounded(px(8.))
        .border_1()
        .cursor_pointer()
        .spot(format!("card:{title}"))
        .child(mark)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
                .child(hint(description, cx)),
        );
    if chosen {
        card.border_color(accent).bg(cx.theme().list_active)
    } else {
        card.border_color(edge(cx))
    }
}

/// A small helper inside a section, such as "All" over a list: text in the
/// accent, not a boxed button.
pub fn helper(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id).small().link().label(label.into())
}

/// A button for something that cannot be undone: solid red, so that it does
/// not read as switched off, with the icon of what it does. The caller adds
/// `on_click`.
pub fn danger_button(
    id: impl Into<ElementId>,
    icon: IconName,
    label: impl Into<SharedString>,
    cx: &App,
) -> Stateful<Div> {
    let red = cx.theme().red;
    div()
        .id(id)
        .flex_none()
        .h(px(32.))
        .px_4()
        .flex()
        .items_center()
        .justify_center()
        .gap_2()
        .rounded(px(6.))
        .bg(red)
        .hover(move |style| style.bg(red.opacity(0.88)))
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .text_color(cx.theme().primary_foreground)
        .cursor_pointer()
        .child(Icon::new(icon).small())
        .child(label.into())
}

/// A bordered box of rows, as the settings have them.
pub fn group(cx: &App) -> Div {
    div()
        .flex()
        .flex_col()
        .rounded(px(8.))
        .border_1()
        .border_color(edge(cx))
}

/// A row of a [`group`]: what is set, with an optional description, at the
/// left and its control at the right. `first` rows have no line above them.
pub fn group_row(
    title: impl Into<SharedString>,
    description: Option<SharedString>,
    control: impl IntoElement,
    first: bool,
    cx: &App,
) -> Div {
    let title = title.into();
    let row = div()
        .px_4()
        .py_3()
        .flex()
        .items_center()
        .gap_4()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(title.clone()),
                )
                .children(description.map(|text| hint(text, cx))),
        )
        .child(
            div()
                .flex_none()
                .child(control)
                .spot(format!("setting:{title}")),
        );
    if first {
        row
    } else {
        row.border_t_1().border_color(edge(cx))
    }
}

/// A figure with its name over it, one of a row of them.
pub fn tile(label: impl Into<SharedString>, value: impl Into<SharedString>, cx: &App) -> Div {
    let (label, value) = (label.into(), value.into());
    driver::say("tile", format!("{label}|{value}"));
    div()
        .flex_1()
        .min_w_0()
        .px_4()
        .py_3()
        .flex()
        .flex_col()
        .gap_1()
        .rounded(px(8.))
        .border_1()
        .border_color(edge(cx))
        .child(hint(label, cx))
        .child(
            div()
                .truncate()
                .text_size(px(18.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(value),
        )
}

/// What a question is about: a line that names it and a muted line of
/// detail.
pub struct Subject {
    pub name: SharedString,
    pub detail: Option<SharedString>,
}

/// A question before something that cannot be undone. `confirm` is the
/// word on the red button.
#[allow(clippy::too_many_arguments)]
pub fn confirm(
    id: &'static str,
    question: impl Into<SharedString>,
    subject: Option<Subject>,
    consequences: impl Into<SharedString>,
    confirm: impl Into<SharedString>,
    on_cancel: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_confirm: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let red = cx.theme().red;
    let border = edge(cx);
    let question = question.into();
    driver::say("question", &question);
    if let Some(subject) = &subject {
        driver::say("question-about", &subject.name);
    }
    let mut text = div().flex_1().min_w_0().flex().flex_col().gap_3().child(
        div()
            .min_h(px(36.))
            .flex()
            .items_center()
            .text_size(px(16.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(question),
    );
    if let Some(subject) = subject {
        text = text.child(
            div()
                .px_3()
                .py_2()
                .flex()
                .flex_col()
                .gap_1()
                .rounded(px(8.))
                .bg(cx.theme().secondary)
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(subject.name),
                )
                .children(subject.detail.map(|detail| hint(detail, cx))),
        );
    }
    text = text.child(
        div()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(consequences.into()),
    );

    let card = div()
        .w(px(Width::S.pixels()))
        .max_w_full()
        .flex()
        .flex_col()
        .rounded(px(12.))
        .border_1()
        .border_color(border)
        .bg(surface(cx))
        .shadow_2xl()
        .overflow_hidden()
        .child(
            div()
                .p(px(PADDING))
                .flex()
                .items_start()
                .gap_4()
                .child(
                    div()
                        .flex_none()
                        .size(px(36.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(red.opacity(0.14))
                        .child(Icon::new(IconName::Trash).text_color(red)),
                )
                .child(text),
        )
        .child(
            div()
                .h(px(60.))
                .px(px(PADDING))
                .flex()
                .items_center()
                .justify_end()
                .gap_2()
                .border_t_1()
                .border_color(border)
                .bg(cx.theme().secondary.opacity(0.4))
                .child(driver::named(
                    "question-no",
                    Button::new(SharedString::from(format!("{id}-cancel")))
                        .outline()
                        .icon(Icon::new(IconName::X))
                        .label(t!("Cancel"))
                        .on_click(on_cancel),
                ))
                .child(
                    danger_button(
                        SharedString::from(format!("{id}-go")),
                        IconName::Trash,
                        confirm,
                        cx,
                    )
                    .spot("question-yes")
                    .on_click(on_confirm),
                ),
        );

    div()
        .id(id)
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .p_4()
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .bg(scrim())
        .child(card)
        .into_any_element()
}
