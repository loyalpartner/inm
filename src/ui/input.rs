//! Shared presentation for the single-line, append-only fields. Callers
//! provide display text (already masked for passwords and Incus tokens).
use crate::theme;
use gpui::{
    App, Context, FocusHandle, InteractiveElement, IntoElement, ParentElement, RenderOnce, Styled,
    Task, Window, div, prelude::FluentBuilder, px,
};
use std::time::Duration;

struct Blink {
    visible: bool,
    _timer: Task<()>,
}

impl Blink {
    fn new(cx: &mut Context<Self>) -> Self {
        let timer = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(530))
                    .await;
                if this
                    .update(cx, |blink, cx| {
                        blink.visible = !blink.visible;
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            visible: true,
            _timer: timer,
        }
    }
}

#[derive(IntoElement)]
pub(super) struct InputText {
    value: String,
    placeholder: &'static str,
    focus: Option<FocusHandle>,
}

pub(super) fn input_text(
    value: String,
    placeholder: &'static str,
    focus: Option<&FocusHandle>,
) -> InputText {
    InputText {
        value,
        placeholder,
        focus: focus.cloned(),
    }
}

impl RenderOnce for InputText {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let empty = self.value.is_empty();
        let active = window.is_window_active() && self.focus.is_some_and(|f| f.is_focused(window));
        let caret = active.then(|| {
            // Local element state drops the timer on blur. A new field or
            // changed length restarts the blink in its visible phase.
            let blink = window.use_keyed_state(("input-blink", self.value.len()), cx, |_, cx| {
                Blink::new(cx)
            });
            div()
                .debug_selector(|| "input-caret".into())
                .w(px(2.))
                .h(px(16.))
                .flex_shrink_0()
                .rounded_sm()
                .when(blink.read(cx).visible, |e| e.bg(theme::accent()))
        });

        let line = div()
            .flex()
            .items_center()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .cursor_text();
        if empty {
            return line.children(caret).child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(theme::faint())
                    .child(self.placeholder),
            );
        }
        if !active {
            return line.child(div().min_w_0().truncate().child(self.value));
        }
        // The spacer absorbs extra space for short values. Once it reaches
        // zero the text clips on the left, keeping the insertion point visible.
        line.justify_end()
            .child(div().flex_shrink_0().child(self.value))
            .children(caret)
            .child(div().min_w_0().flex_1())
    }
}
