//! One desktop, one input stream. Both views share the decoded image.
use crate::{
    ConsoleTab, Overlay, Resource, Workspace, guest_position,
    rdp_session::DUAL_DESKTOP,
    session::{InputEvent, Screen},
    theme,
};
use gpui::{
    AppContext, Bounds, ContentMask, Context, FocusHandle, InteractiveElement, IntoElement,
    ParentElement, Pixels, Point, Render, RenderImage, StatefulInteractiveElement, Styled,
    StyledImage, WeakEntity, Window, WindowBounds, WindowOptions, canvas, div, img, point, px,
    size,
};
use std::{cell::Cell, collections::VecDeque, rc::Rc, sync::Arc};
use uuid::Uuid;

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum MonitorView {
    #[default]
    Both,
    Primary,
    Secondary,
    // A stale close or input event must never address a newly opened window.
    Detached(Uuid),
}

impl ConsoleTab {
    pub(super) fn dual_requested(&self) -> bool {
        matches!(&self.id, Resource::Rdp(p) if p.dual_monitor)
    }

    pub(super) fn fits_dual_frame(frame: &RenderImage) -> bool {
        let size = frame.size(0);
        let (w, h) = DUAL_DESKTOP;
        (u32::from(size.width), u32::from(size.height)) == (w.into(), h.into())
    }

    fn screens(&self) -> Option<[Screen; 2]> {
        if let Resource::Vnc(_) = self.id {
            return self.vnc_screens;
        }
        (self.dual_confirmed
            && self.rdp.is_some()
            && self.challenge.is_none()
            && self.dual_requested()
            && self.frame.as_deref().is_some_and(Self::fits_dual_frame))
        .then(rdp_screens)
    }

    pub(crate) fn dual_ready(&self) -> bool {
        self.screens().is_some()
    }

    pub(crate) fn default_monitor(&self) -> MonitorView {
        if self.vnc_screens.is_some() {
            MonitorView::Primary
        } else {
            MonitorView::Both
        }
    }

    pub(crate) fn screen(&self) -> Option<Screen> {
        Some(self.monitor.region(self.frame_size()?, self.screens()))
    }
}

fn rdp_screens() -> [Screen; 2] {
    let (w, h) = DUAL_DESKTOP;
    let (width, height) = (u32::from(w / 2), u32::from(h));
    [
        Screen::new(0, 0, width, height),
        Screen::new(width, 0, width, height),
    ]
}

impl MonitorView {
    pub(crate) fn detached(self) -> bool {
        matches!(self, Self::Detached(_))
    }

    fn region(self, (w, h): (u32, u32), screens: Option<[Screen; 2]>) -> Screen {
        match (self, screens) {
            (Self::Primary | Self::Detached(_), Some([primary, _])) => primary,
            (Self::Secondary, Some([_, secondary])) => secondary,
            _ => Screen::new(0, 0, w, h),
        }
    }
}

impl Screen {
    pub(crate) fn position(self, bounds: Bounds<Pixels>, p: Point<Pixels>) -> Option<(i32, i32)> {
        let (x, y) = guest_position(bounds, (self.width, self.height), p)?;
        Some((x + self.x as i32, y + self.y as i32))
    }

    pub(super) fn image(self, frame: Arc<RenderImage>) -> gpui::AnyElement {
        let dimensions = frame.size(0);
        let (fw, fh) = (u32::from(dimensions.width), u32::from(dimensions.height));
        if (self.width, self.height) == (fw, fh) {
            return img(frame)
                .size_full()
                .object_fit(gpui::ObjectFit::Contain)
                .into_any_element();
        }
        // Clip in the GPU, including the letterbox margins. Do not allocate
        // two RGBA frame buffers or let the other monitor leak into a margin.
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let (width, height) = (self.width as f32, self.height as f32);
                let scale = (f32::from(bounds.size.width) / width)
                    .min(f32::from(bounds.size.height) / height);
                if scale <= 0. {
                    return;
                }
                let (w, h) = (px(width * scale), px(height * scale));
                let origin = bounds.origin
                    + point((bounds.size.width - w) / 2., (bounds.size.height - h) / 2.);
                let mask = ContentMask {
                    bounds: Bounds::new(origin, size(w, h)),
                };
                let offset = point(px(self.x as f32 * scale), px(self.y as f32 * scale));
                let full = Bounds::new(
                    origin - offset,
                    size(px(fw as f32 * scale), px(fh as f32 * scale)),
                );
                window.with_content_mask(Some(mask), |window| {
                    let _ = window.paint_image(full, Default::default(), frame, 0, false);
                });
            },
        )
        .size_full()
        .into_any_element()
    }
}

impl Workspace {
    pub(super) fn monitor_controls(
        &self,
        tab: &ConsoleTab,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let serial = tab.serial;
        div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .rounded_md()
            .bg(theme::bg())
            .p(px(2.))
            .children(
                [
                    ("总览", Some(MonitorView::Both)),
                    ("主屏", Some(MonitorView::Primary)),
                    ("副屏", Some(MonitorView::Secondary)),
                    (
                        if tab.monitor.detached() {
                            "收回"
                        } else {
                            "分窗"
                        },
                        None,
                    ),
                ]
                .into_iter()
                .enumerate()
                .map(|(i, (label, view))| {
                    let selected =
                        view.map_or_else(|| tab.monitor.detached(), |v| v == tab.monitor);
                    div()
                        .id(("monitor", i))
                        .debug_selector(move || format!("monitor-{i}"))
                        .text_xs()
                        .cursor_pointer()
                        .rounded_sm()
                        .px(px(7.))
                        .py(px(2.))
                        .bg(if selected {
                            theme::selected()
                        } else {
                            theme::bg()
                        })
                        .text_color(if selected {
                            theme::accent()
                        } else {
                            theme::dim()
                        })
                        .hover(|el| el.text_color(theme::text()))
                        .child(label)
                        .on_click(cx.listener(move |s, _, w, cx| {
                            let Some(tab) = s
                                .active_tab()
                                .filter(|t| t.serial == serial && t.dual_ready())
                            else {
                                return;
                            };
                            if let Some(view) = view {
                                s.change_monitor(view, cx);
                            } else if tab.monitor.detached() {
                                s.restore_monitor(cx);
                            } else {
                                s.open_secondary(w, cx);
                            }
                        }))
                }),
            )
    }

    fn change_monitor(&mut self, view: MonitorView, cx: &mut Context<Self>) {
        self.release_input();
        self.console_layout.set(None);
        if let Some(tab) = self.active_tab_mut() {
            tab.monitor = view;
        }
        cx.notify();
    }

    pub(super) fn restore_monitor(&mut self, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_tab() {
            self.change_monitor(tab.default_monitor(), cx);
        }
    }

    fn open_secondary(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab() else { return };
        let Some([_, secondary]) = tab.screens() else {
            return;
        };
        let title = if tab.vnc_screens.is_some() {
            "inm · VNC 副屏"
        } else {
            "inm · Windows 副屏"
        };
        let aspect = secondary.width as f32 / secondary.height as f32;
        let token = MonitorView::Detached(Uuid::new_v4());
        self.change_monitor(token, cx);
        let current = window.display(cx).map(|d| d.id());
        let other = cx.displays().into_iter().find(|d| Some(d.id()) != current);
        let display_id = other.as_ref().map(|d| d.id()).or(current);
        let width = other.map_or(960_f32.min(720. * aspect), |d| {
            let area = d.bounds().size;
            f32::from(area.width).min(f32::from(area.height) * aspect) * 0.9
        });
        let bounds = Bounds::centered(display_id, size(px(width), px(width / aspect)), cx);
        let options = WindowOptions {
            display_id,
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some(title.into()),
                ..Default::default()
            }),
            focus: false,
            ..Default::default()
        };
        let parent = cx.weak_entity();
        let focus = self.console_focus.clone();
        cx.defer(move |cx| {
            let Some(owner) = parent.upgrade() else {
                return;
            };
            if owner
                .read(cx)
                .active_tab()
                .is_none_or(|t| t.monitor != token)
            {
                return;
            }
            let result = cx.open_window(options, |w, cx| {
                cx.new(|cx| {
                    cx.observe_in(&owner, w, move |_, owner, w, cx| {
                        if owner
                            .read(cx)
                            .active_tab()
                            .is_some_and(|t| t.monitor == token && t.dual_ready())
                        {
                            cx.notify();
                        } else {
                            w.remove_window();
                        }
                    })
                    .detach();
                    cx.observe_release_in(&owner, w, |_, _, w, _| w.remove_window())
                        .detach();
                    cx.on_release(|this: &mut Secondary, cx| {
                        let _ = this.parent.update(cx, |s, cx| {
                            if s.active_tab().is_some_and(|t| t.monitor == this.token) {
                                s.restore_monitor(cx);
                            }
                        });
                    })
                    .detach();
                    cx.observe_window_activation(w, |this: &mut Secondary, w, cx| {
                        if w.is_window_active() {
                            crate::input_source::switch_to_ascii_capable();
                        } else {
                            crate::input_source::restore();
                            this.dispatch(cx, |s, _| {
                                s.release_on_blur();
                                s.held_modifiers = Default::default();
                            });
                        }
                    })
                    .detach();
                    w.focus(&focus);
                    Secondary {
                        region: secondary,
                        token,
                        parent,
                        focus,
                        bounds: Default::default(),
                        frames: Default::default(),
                    }
                })
            });
            if result.is_err() {
                owner.update(cx, |s, cx| {
                    if s.active_tab().is_some_and(|t| t.monitor == token) {
                        s.restore_monitor(cx);
                        s.report_error("无法打开副屏窗口");
                    }
                });
            }
        });
    }
}

struct Secondary {
    region: Screen,
    token: MonitorView,
    parent: WeakEntity<Workspace>,
    focus: FocusHandle,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    frames: VecDeque<Arc<RenderImage>>,
}

impl Secondary {
    fn dispatch(
        &self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Workspace, &mut Context<Workspace>),
    ) {
        let _ = self.parent.update(cx, |s, cx| {
            if matches!(s.overlay, Overlay::None)
                && s.active_tab()
                    .is_some_and(|t| t.monitor == self.token && t.dual_ready())
            {
                f(s, cx);
            }
        });
    }
    fn motion(&self, s: &Workspace, p: Point<Pixels>) -> bool {
        let Some(bounds) = self.bounds.get() else {
            return false;
        };
        let Some(tab) = s.active_tab() else {
            return false;
        };
        let Some((x, y)) = self.region.position(bounds, p) else {
            return false;
        };
        tab.handle.send_input(InputEvent::MouseMotion { x, y });
        true
    }
}

impl Render for Secondary {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let frame = self.parent.upgrade().and_then(|owner| {
            owner
                .read(cx)
                .active_tab()
                .filter(|t| t.monitor == self.token && t.dual_ready())
                .and_then(|t| t.frame.clone())
        });
        let Some(frame) = frame else {
            w.remove_window();
            return div().id("secondary");
        };
        // This window may have a separate sprite atlas and repaint cadence.
        if self
            .frames
            .back()
            .is_none_or(|last| !Arc::ptr_eq(last, &frame))
        {
            self.frames.push_back(frame.clone());
            if self.frames.len() > 3
                && let Some(old) = self.frames.pop_front()
            {
                let _ = w.drop_image(old);
            }
        }
        let bounds = self.bounds.clone();
        let screen = div()
            .id("secondary")
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(gpui::rgb(0))
            .track_focus(&self.focus)
            .child(
                canvas(move |b, _, _| bounds.set(Some(b)), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .child(self.region.image(frame))
            .on_key_down(cx.listener(|this, e: &gpui::KeyDownEvent, w, cx| {
                this.dispatch(cx, |s, cx| s.guest_key_down(e, w, cx, true))
            }))
            .on_key_up(cx.listener(|this, e: &gpui::KeyUpEvent, _, cx| {
                this.dispatch(cx, |s, _| s.send_key(&e.keystroke, false))
            }))
            .on_modifiers_changed(cx.listener(|this, e: &gpui::ModifiersChangedEvent, _, cx| {
                this.dispatch(cx, |s, _| {
                    s.sync_modifiers(e.modifiers);
                    s.sync_capslock(e.capslock);
                })
            }))
            .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| {
                this.dispatch(cx, |s, _| {
                    this.motion(s, e.position);
                })
            }))
            .on_scroll_wheel(cx.listener(|this, e: &gpui::ScrollWheelEvent, _, cx| {
                this.dispatch(cx, |s, _| {
                    if this.motion(s, e.position) {
                        s.send_mouse_scroll(e);
                    }
                })
            }));
        super::console::POINTER_BUTTONS
            .into_iter()
            .fold(screen, |screen, (button, code)| {
                screen
                    .on_mouse_down(
                        button,
                        cx.listener(move |this, e: &gpui::MouseDownEvent, w, cx| {
                            this.dispatch(cx, |s, _| {
                                if this.motion(s, e.position) {
                                    w.focus(&this.focus);
                                    s.send_mouse_button(code, true);
                                }
                            })
                        }),
                    )
                    .on_mouse_up(
                        button,
                        cx.listener(move |this, e: &gpui::MouseUpEvent, _, cx| {
                            this.dispatch(cx, |s, _| {
                                if s.pressed_buttons.contains(&code) {
                                    this.motion(s, e.position);
                                    s.send_mouse_button(code, false);
                                }
                            })
                        }),
                    )
                    .on_mouse_up_out(
                        button,
                        cx.listener(move |this, _, _, cx| {
                            this.dispatch(cx, |s, _| s.send_mouse_button(code, false))
                        }),
                    )
            })
    }
}

#[test]
fn dual_monitor_coordinates_exclude_bars_and_other_half() {
    use MonitorView::*;
    let region = |view: MonitorView| view.region((3840, 1080), Some(rdp_screens()));
    let bounds = Bounds::new(point(px(10.), px(20.)), size(px(1000.), px(540.)));
    let pos = |x, y| point(px(x), px(y));
    assert_eq!(
        region(Primary).position(bounds, pos(30., 20.)),
        Some((0, 0))
    );
    assert_eq!(
        region(Secondary).position(bounds, pos(30., 20.)),
        Some((1920, 0))
    );
    assert_eq!(
        region(Secondary).position(bounds, pos(989.5, 559.5)),
        Some((3839, 1079))
    );
    assert_eq!(region(Secondary).position(bounds, pos(990., 230.)), None);
    assert_eq!(region(Primary).position(bounds, pos(29., 200.)), None);
    assert_eq!(region(Both).position(bounds, pos(510., 25.)), None);
    assert_eq!(
        region(Detached(uuid::Uuid::nil())).position(bounds, pos(510., 290.)),
        Some((960, 540))
    );
}
