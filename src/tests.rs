use super::*;
use gpui::{MouseButton, TestAppContext, point};

fn click_ui(cx: &mut gpui::VisualTestContext, id: &'static str) {
    let point = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("missing {id}"))
        .center();
    cx.simulate_click(point, Default::default());
}

fn id(name: &str) -> VmId {
    VmId {
        project: "test".into(),
        name: name.to_owned().into(),
    }
}

fn resource(name: &str) -> Resource {
    Resource::Incus {
        remote: "mock".into(),
        vm: id(name),
    }
}

pub(super) fn manager(window: &mut Window, cx: &mut Context<Workspace>) -> Workspace {
    let mut state = Workspace::new(
        cx,
        "mock".into(),
        Err("no network".into()),
        vec![incus_remote::Entry {
            name: "mock".into(),
            address: "unix://".into(),
            default: true,
        }],
        scancode::HostLayout::Qwerty,
    );
    state.set_vms(vec![Vm {
        id: id("demo"),
        state: incus::Status::Stopped,
        location: "".into(),
    }]);
    window.focus(&state.console_focus);
    state
}

#[test]
fn element_ids_preserve_the_project_boundary() {
    let mut a = id("one");
    a.project = "dev-a".into();
    let mut b = id("a-one");
    b.project = "dev".into();
    assert_ne!(ui::element_id(&a, "vm"), ui::element_id(&b, "vm"));
}

#[test]
fn letterboxing_and_last_pixel() {
    let area = Bounds {
        origin: point(px(10.), px(20.)),
        size: size(px(200.), px(100.)),
    };
    let pos = |x, y| guest_position(area, (100, 100), point(px(x), px(y)));
    assert_eq!(pos(59.9, 22.), None);
    assert_eq!(pos(60., 20.), Some((0, 0)));
    assert_eq!(pos(159.9, 119.9), Some((99, 99)));
    assert_eq!(pos(160., 100.), None);
    assert_eq!(guest_position(area, (0, 1), area.center()), None);
}

#[gpui::test]
fn stale_refresh_cannot_overwrite_new_data_or_clear_action_errors(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    cx.update(|_, app| {
        view.update(app, |state, _| {
            state.incus.remote_epoch = 2;
            state.incus.refreshing = true;
            state.report_error("operation failed");
            state.push_message("stale".into(), Severity::ListError);
            assert!(!state.apply_list(0, Ok(vec![])));
            assert!(!state.apply_list(1, Err("offline".into())));
            assert!(state.incus.refreshing);
            assert_eq!(state.incus.vms.len(), 1);
            assert!(state.apply_list(2, Ok(vec![])));
            assert_eq!(state.messages.len(), 1);
            assert_eq!(state.messages[0].text, "operation failed");
        })
    });
}

#[gpui::test]
fn delayed_disconnect_and_connection_order(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    cx.update(|window, app| {
        view.update(app, |s, cx| {
            s.attach_console(1, resource("a"), session::ConsoleHandle::channel().0);
            s.close_tab(&resource("a"));
            s.wanted = Some(3);
            s.open_palette(window, cx);
            s.attach_console(3, resource("a"), session::ConsoleHandle::channel().0);
            s.attach_console(2, resource("b"), session::ConsoleHandle::channel().0);
            assert!(s.palette_focus.is_focused(window));
            assert!(!s.end_session(1));
            assert!(s.active.as_ref() == Some(&resource("a")));
            assert!(s.messages.is_empty());
            assert!(s.end_session(3));
            assert!(s.active.as_ref() == Some(&resource("b")));
        })
    });
}

#[gpui::test]
fn tab_change_releases_keys_and_buttons_on_original_guest(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    let (a, mut arx) = session::ConsoleHandle::channel();
    let (b, mut brx) = session::ConsoleHandle::channel();
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.attach_console(1, resource("a"), a);
            s.attach_console(2, resource("b"), b);
            s.send_mouse_button(1, true);
            cx.notify();
        })
    });
    cx.run_until_parked();
    cx.simulate_modifiers_change(gpui::Modifiers {
        shift: true,
        ..Default::default()
    });
    cx.update(|_, app| {
        view.update(app, |s, _| {
            s.set_active(Some(resource("b")));
            s.send_mouse_button(1, false);
        })
    });
    cx.simulate_modifiers_change(Default::default());
    assert!(matches!(
        arx.try_recv(),
        Ok(InputEvent::MouseButton { pressed: true, .. })
    ));
    assert!(matches!(arx.try_recv(), Ok(InputEvent::KeyPress(42))));
    assert!(matches!(arx.try_recv(), Ok(InputEvent::KeyRelease(42))));
    assert!(matches!(
        arx.try_recv(),
        Ok(InputEvent::MouseButton { pressed: false, .. })
    ));
    assert!(brx.try_recv().is_err());
}

#[gpui::test]
fn palette_and_details_block_guest_input(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    let (a, mut rx) = session::ConsoleHandle::channel();
    cx.update(|window, app| {
        view.update(app, |s, cx| {
            s.attach_console(1, resource("a"), a);
            let frame = image::Frame::new(image::RgbaImage::new(64, 64));
            s.tabs[0].frame = Some(Arc::new(RenderImage::new(smallvec::smallvec![frame])));
            s.open_palette(window, cx);
        })
    });
    cx.run_until_parked();
    let pos = cx.debug_bounds("choice-demo").unwrap().center();
    cx.simulate_mouse_down(pos, MouseButton::Left, Default::default());
    assert!(cx.update(|_, app| view.read(app).overlay.palette().is_some()));
    cx.simulate_mouse_up(pos, MouseButton::Left, Default::default());
    assert!(cx.update(|_, app| view.read(app).overlay.palette().is_none()));
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.overlay = Overlay::Details {
                id: id("demo"),
                data: Box::new(None),
            };
            cx.notify();
        })
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("a");
    assert!(rx.try_recv().is_err());
}

#[gpui::test]
fn remote_menu_waits_for_click_and_manager_can_cancel(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.incus.remote = Ok(Arc::new(Remote::Local("unused".into())));
            cx.notify();
        })
    });
    cx.run_until_parked();
    let toggle = cx.debug_bounds("sidebar-settings").unwrap().center();
    cx.simulate_click(toggle, Default::default());
    let pos = cx.debug_bounds("settings-shortcuts").unwrap().center();
    cx.simulate_mouse_down(pos, MouseButton::Left, Default::default());
    assert!(cx.update(|_, app| matches!(
        view.read(app).overlay,
        Overlay::SidebarMenu(ui::SidebarMenu::Settings, _)
    )));
    cx.simulate_mouse_up(pos, MouseButton::Left, Default::default());
    assert!(cx.update(|_, app| matches!(view.read(app).overlay, Overlay::Tools(_))));
    cx.simulate_keystrokes("escape");
    assert!(cx.update(|_, app| matches!(view.read(app).overlay, Overlay::None)));
    cx.update(|window, app| {
        view.update(app, |s, cx| {
            s.overlay = Overlay::Remotes(Box::default());
            window.focus(&s.remote_focus);
            cx.notify();
        })
    });
    cx.run_until_parked();
    let add = cx.debug_bounds("add-remote").unwrap().center();
    cx.simulate_click(add, Default::default());
    assert!(cx.debug_bounds("remote-save").is_some());
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("add-remote").is_some());
    cx.simulate_keystrokes("escape");
    assert!(cx.update(|_, app| matches!(view.read(app).overlay, Overlay::None)));
}

#[tokio::test]
async fn operation_and_console_keep_the_original_remote() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{UnixListener, UnixStream};
    async fn receive(listener: &UnixListener) -> (UnixStream, String) {
        let (mut peer, _) = listener.accept().await.unwrap();
        let mut buf = Vec::new();
        while !buf.ends_with(b"\r\n\r\n") {
            buf.push(peer.read_u8().await.unwrap());
        }
        let headers = String::from_utf8(buf).unwrap();
        let len = headers
            .lines()
            .find_map(|l| l.strip_prefix("content-length: "))
            .unwrap_or("0")
            .parse()
            .unwrap();
        peer.read_exact(&mut vec![0; len]).await.unwrap();
        (peer, headers.lines().next().unwrap().to_owned())
    }
    async fn reply(mut peer: UnixStream, body: &str) {
        peer.write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    }
    let dir = std::env::temp_dir().join(format!("inm-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let a = UnixListener::bind(dir.join("a")).unwrap();
    let b = UnixListener::bind(dir.join("b")).unwrap();
    let mut selected = Arc::new(Remote::Local(dir.join("a")));
    tokio::time::timeout(Duration::from_secs(5),async{
        let remote=selected.clone();
        let job=tokio::spawn(async move{
            incus::stop(&remote,&id("demo")).await.unwrap();
            let op=incus::open_console(&remote,&id("demo"),false).await.unwrap();
            assert!(incus::operation_websocket(&remote,&op.id,&op.control_secret).await.is_err());
        });
        let (peer,req)=receive(&a).await;
        assert!(req.starts_with("PUT /1.0/instances/demo/state?project=test "));
        selected=Arc::new(Remote::Local(dir.join("b")));
        reply(peer,r#"{"metadata":{"id":"fromA"}}"#).await;
        let (peer,req)=receive(&a).await;
        assert!(req.contains("/operations/fromA/wait?"));
        reply(peer,r#"{"metadata":{"status_code":200}}"#).await;
        let (peer,req)=receive(&a).await;
        assert!(req.starts_with("POST /1.0/instances/demo/console"));
        reply(peer,r#"{"metadata":{"id":"opA","metadata":{"fds":{"0":"fakeData","control":"fakeControl"}}}}"#).await;
        let (peer,req)=receive(&a).await;
        assert!(req.contains("/operations/opA/websocket?secret=fakeControl"));
        drop(peer);
        job.await.unwrap();
    }).await.unwrap();
    let job = tokio::spawn(async move { incus::list_vms(&selected).await });
    let (_silent, req) = receive(&b).await;
    assert!(req.starts_with("GET /1.0/instances?"));
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(60)).await;
    assert!(job.await.unwrap().is_err_and(|e| e.contains("超时")));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[gpui::test]
fn switching_providers_keeps_sessions_and_never_confuses_remote_names(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    let profile = rdp::Profile::new(None, "example.test", "alice", "demo", "test").unwrap();
    let desk = Resource::Rdp(Arc::new(profile));
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            let vm = resource("demo");
            s.attach_console(1, vm.clone(), session::ConsoleHandle::channel().0);
            s.attach_console(2, desk.clone(), session::ConsoleHandle::channel().0);
            s.set_active(Some(desk.clone()));
            s.activate_remote("another".into(), Err("offline".into()), w, cx);
            assert_eq!(s.tabs.len(), 2);
            assert!(s.active.as_ref() == Some(&desk));
            let other = s.incus_resource(&id("demo"));
            assert!(!s.is_open(&other));
            s.attach_console(3, other.clone(), session::ConsoleHandle::channel().0);
            assert_ne!(vm.element_id("tab"), other.element_id("tab"));
            s.rekey_remote("mock", Some("renamed"));
            assert!(!s.is_open(&vm));
            s.rekey_remote("another", None);
            assert!(!s.is_open(&other));
            assert!(s.is_open(&desk));
            assert!(s.end_session(2));
            assert!(s.active_tab().unwrap().disconnected.is_some());
            s.close_tab(&desk);
            s.attach_console(4, desk.clone(), session::ConsoleHandle::channel().0);
            assert!(!s.end_session(2));
            assert!(s.is_open(&desk));
        })
    });
}

#[gpui::test]
fn rdp_form_is_independent_of_incus_and_does_not_forward_or_save_passwords(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("rdp.json");
    let (view, cx) = cx.add_window_view(manager);
    let (handle, mut inputs) = session::ConsoleHandle::channel();
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.rdp = rdp::RdpProvider::open(Some(path.clone()));
            s.attach_console(1, resource("demo"), handle);
            cx.notify();
        })
    });
    cx.run_until_parked();
    click_ui(cx, "connection-add");
    let add = cx.debug_bounds("rdp-add").unwrap().center();
    cx.simulate_click(add, Default::default());
    cx.simulate_keystrokes("p c tab a l i c e tab s e c r e t escape");
    assert!(!path.exists());
    cx.simulate_keystrokes("cmd-n");
    assert!(cx.debug_bounds("rdp-connect").is_some());
    cx.simulate_keystrokes("p c tab a l i c e tab s e c r e t tab w i n tab d e v");
    for control in ["rdp-audio-1", "rdp-display-1"] {
        let button = cx.debug_bounds(control).unwrap().center();
        cx.simulate_click(button, Default::default());
    }
    let save = cx.debug_bounds("rdp-save").unwrap().center();
    cx.simulate_click(save, Default::default());
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("secret") && !text.contains("password"));
    let saved = rdp::RdpProvider::open(Some(path.clone()));
    assert!(saved.items[0].audio && saved.items[0].dual_monitor);
    assert!(text.contains("alice") && text.contains("pc:3389"));
    assert!(inputs.try_recv().is_err());
    cx.simulate_keystrokes("cmd-p d e v");
    assert!(cx.debug_bounds("choice-win").is_some());
    cx.simulate_keystrokes("enter");
    assert!(cx.debug_bounds("rdp-remove").is_some());
    let remove = cx.debug_bounds("rdp-remove").unwrap().center();
    cx.simulate_click(remove, Default::default());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    let confirm = cx.debug_bounds("rdp-remove").unwrap().center();
    cx.simulate_click(confirm, Default::default());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "[]");
}

#[test]
fn saved_targets_preserve_identity_and_refuse_stale_or_malformed_files() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("rdp.json");
    let mut profiles = rdp::RdpProvider::open(Some(path.clone()));
    let mut stale = rdp::RdpProvider::open(Some(path.clone()));
    let mut p = rdp::Profile::new(None, "pc", "alice", "work", "dev").unwrap();
    let other = rdp::Profile::new(None, "pc", "domain\\bob", "work", "dev").unwrap();
    let id = p.id;
    profiles.update(p.clone(), false).unwrap();
    assert!(stale.update(other.clone(), false).is_err());
    profiles.update(other, false).unwrap();
    p.address = "pc2:3391".into();
    p.name = "renamed".into();
    profiles.update(p.clone(), false).unwrap();
    let read = rdp::RdpProvider::open(Some(path.clone()));
    assert_eq!(read.items.len(), 2);
    assert!(read.items.iter().any(|item| item.id == id && item == &p));
    std::fs::write(&path, "invalid").unwrap();
    let mut invalid = rdp::RdpProvider::open(Some(path.clone()));
    assert!(invalid.error.is_some());
    assert!(invalid.update(p, false).is_err());
    assert_eq!(std::fs::read_to_string(path).unwrap(), "invalid");
}

#[gpui::test]
fn screenshot_keeps_the_original_guest_frame_and_cancels_cleanly(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("desk");
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.attach_console(1, resource("test"), session::ConsoleHandle::channel().0);
            let bgra =
                image::RgbaImage::from_raw(2, 1, vec![30, 20, 10, 255, 60, 50, 40, 255]).unwrap();
            s.tabs[0].frame = Some(Arc::new(RenderImage::new(smallvec::smallvec![
                image::Frame::new(bgra)
            ])));
            cx.notify();
        })
    });
    cx.run_until_parked();
    let button = cx.debug_bounds("screenshot").unwrap().center();
    cx.simulate_click(button, Default::default());
    cx.run_until_parked();
    let image = cx.update(|_, app| app.read_from_clipboard().unwrap());
    let [gpui::ClipboardEntry::Image(png)] = image.entries() else {
        panic!("expected a clipboard image")
    };
    let copied = image::load_from_memory(&png.bytes).unwrap().to_rgba8();
    assert_eq!(copied.dimensions(), (2, 1));
    assert_eq!(copied.as_raw(), &[10, 20, 30, 255, 40, 50, 60, 255]);
    cx.update(|_, app| app.write_to_clipboard(gpui::ClipboardItem::new_string("old".into())));
    cx.simulate_keystrokes("cmd-shift-s");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| app.read_from_clipboard().unwrap()),
        image
    );
    cx.update(|_, app| app.write_to_clipboard(gpui::ClipboardItem::new_string("keep".into())));
    let save = cx.debug_bounds("save-screenshot").unwrap().center();
    cx.simulate_click(save, Default::default());
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    assert!(cx.update(|_, app| view.read(app).screenshot_task.is_none()));
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    assert_eq!(
        cx.update(|_, app| app.read_from_clipboard().unwrap().text())
            .as_deref(),
        Some("keep")
    );
    cx.simulate_keystrokes("cmd-alt-shift-s");
    cx.update(|_, app| view.update(app, |s, _| s.close_tab(&resource("test"))));
    cx.simulate_new_path_selection(|_| Some(path.clone()));
    cx.run_until_parked();
    let saved = image::open(path.with_extension("png")).unwrap().to_rgba8();
    assert_eq!(saved.dimensions(), (2, 1));
    assert_eq!(saved.as_raw(), &[10, 20, 30, 255, 40, 50, 60, 255]);
    assert!(cx.update(|_, app| view.read(app).screenshot_task.is_none()));
}

#[gpui::test]
fn dynamic_desktop_follows_only_the_visible_rdp_pane(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    let (resize, sizes) = tokio::sync::watch::channel(None);
    let (input, _) = ironrdp_client::rdp::RdpInputSender::channel(4);
    let desktop = Resource::Rdp(Arc::new(
        rdp::Profile::new(None, "pc", "a", "", "").unwrap(),
    ));
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.attach_console(1, desktop.clone(), session::ConsoleHandle::channel().0);
            s.active_tab_mut().unwrap().rdp = Some(rdp_session::Control {
                resize: Some(resize),
                clipboard: rdp_clipboard::Clipboard::new(input),
            });
            s.attach_console(2, resource("other"), session::ConsoleHandle::channel().0);
            cx.notify();
        })
    });
    cx.run_until_parked();
    let initial = sizes.borrow().expect("RDP pane should have a size");
    cx.simulate_keystrokes("cmd-b");
    cx.run_until_parked();
    let wider = sizes.borrow().unwrap();
    assert!(wider.size.0 > initial.size.0 && wider.size.1 == initial.size.1);
    cx.simulate_keystrokes("cmd-2");
    cx.run_until_parked();
    assert!(sizes.borrow().is_none());
    cx.simulate_keystrokes("cmd-1");
    cx.run_until_parked();
    assert_eq!(*sizes.borrow(), Some(wider));
}

#[gpui::test]
fn screenshot_copy_survives_leaving_the_tab_and_ignores_missing_frames(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    cx.update(|window, app| {
        app.write_to_clipboard(gpui::ClipboardItem::new_string("original".into()));
        view.update(app, |s, cx| {
            let profile = rdp::Profile::new(None, "pc", "user", "", "").unwrap();
            let id = Resource::Rdp(Arc::new(profile));
            s.attach_console(1, id.clone(), session::ConsoleHandle::channel().0);
            s.screenshot(Screenshot::Copy, window, cx);
            assert!(s.screenshot_task.is_none());
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some("original")
            );
            let bgra = image::RgbaImage::from_pixel(1, 1, image::Rgba([8, 42, 77, 255]));
            s.tabs[0].frame = Some(Arc::new(RenderImage::new(smallvec::smallvec![
                image::Frame::new(bgra)
            ])));
            s.screenshot(Screenshot::Copy, window, cx);
            s.close_tab(&id);
        });
    });
    cx.run_until_parked();
    let item = cx.update(|_, app| app.read_from_clipboard().unwrap());
    let [gpui::ClipboardEntry::Image(image)] = item.entries() else {
        panic!("expected PNG")
    };
    assert_eq!(
        image::load_from_memory(&image.bytes)
            .unwrap()
            .to_rgba8()
            .as_raw(),
        &[77, 42, 8, 255]
    );
}

#[gpui::test]
fn remote_copy_is_scoped_to_the_focused_tab(cx: &mut TestAppContext) {
    use ironrdp_cliprdr::{
        backend::CliprdrBackend,
        pdu::{ClipboardFormat, ClipboardFormatId, FormatDataResponse},
    };
    let (_client, mut clipboard) = rdp_clipboard::tests::fixture();
    let formats = [ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)];
    let (view, cx) = cx.add_window_view(manager);
    let (handle, mut inputs) = session::ConsoleHandle::channel();
    cx.update(|window, app| {
        window.activate_window();
        app.write_to_clipboard(gpui::ClipboardItem::new_string("local".into()));
        view.update(app, |s, cx| {
            let profile = rdp::Profile::new(None, "pc", "user", "", "").unwrap();
            s.attach_console(1, Resource::Rdp(Arc::new(profile)), handle);
            let tab = s.active_tab_mut().unwrap();
            tab.rdp = Some(rdp_session::Control {
                resize: None,
                clipboard: clipboard.clone(),
            });
            let frame = image::Frame::new(image::RgbaImage::new(2, 1));
            tab.frame = Some(Arc::new(RenderImage::new(smallvec::smallvec![frame])));
            s.attach_console(2, resource("other"), session::ConsoleHandle::channel().0);
            cx.notify();
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-c");
    clipboard.on_remote_copy(&formats);
    cx.simulate_keystrokes("cmd-2 cmd-1");
    clipboard.on_format_data_response(FormatDataResponse::new_unicode_string("stale"));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| app.read_from_clipboard().unwrap().text())
            .as_deref(),
        Some("local")
    );
    cx.simulate_keystrokes("cmd-c");
    clipboard.on_remote_copy(&formats);
    clipboard.on_format_data_response(FormatDataResponse::new_unicode_string("中文\r\n🖥"));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| app.read_from_clipboard().unwrap().text())
            .as_deref(),
        Some("中文\n🖥")
    );
    assert!(inputs.try_recv().is_err());

    // Clipboard images go through the same command path as guest text.
    use image::ImageEncoder;
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(&[30, 70, 90, 255], 1, 1, image::ExtendedColorType::Rgba8)
        .unwrap();
    cx.simulate_keystrokes("cmd-c");
    clipboard.on_remote_copy(&[ClipboardFormat::new(ClipboardFormatId::CF_DIB)]);
    let dib = ironrdp_cliprdr_format::bitmap::png_to_cf_dib(&png).unwrap();
    clipboard.on_format_data_response(FormatDataResponse::new_data(dib));
    cx.run_until_parked();
    let item = cx.update(|_, app| app.read_from_clipboard().unwrap());
    let [gpui::ClipboardEntry::Image(img)] = item.entries() else {
        panic!("expected image");
    };
    assert_eq!(
        image::load_from_memory(&img.bytes)
            .unwrap()
            .into_rgba8()
            .as_raw(),
        &[30, 70, 90, 255]
    );
    cx.simulate_keystrokes("cmd-v");
    cx.run_until_parked();
    assert!(clipboard.is_offering_image());
    clipboard.on_format_list_response(true);
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-2 cmd-1");
    assert!(!clipboard.is_offering_image());

    // The real key sequence must reach Windows exactly once, even in a
    // terminal where Ctrl+C interrupts a command without copying anything.
    let ctrl_c = |cx: &mut gpui::VisualTestContext| {
        cx.simulate_modifiers_change(gpui::Modifiers {
            control: true,
            ..Default::default()
        });
        cx.simulate_keystrokes("ctrl-c");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("ctrl-c").unwrap(),
        });
        cx.simulate_modifiers_change(Default::default());
    };
    ctrl_c(cx);
    assert!(matches!(inputs.try_recv(), Ok(InputEvent::KeyPress(0x1d))));
    assert!(matches!(inputs.try_recv(), Ok(InputEvent::KeyPress(0x2e))));
    assert!(matches!(
        inputs.try_recv(),
        Ok(InputEvent::KeyRelease(0x2e))
    ));
    assert!(matches!(
        inputs.try_recv(),
        Ok(InputEvent::KeyRelease(0x1d))
    ));
    assert!(inputs.try_recv().is_err());
    clipboard.on_remote_copy(&formats);
    clipboard.on_format_data_response(FormatDataResponse::new_unicode_string("physical"));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| app.read_from_clipboard().unwrap().text())
            .as_deref(),
        Some("physical")
    );

    ctrl_c(cx);
    cx.executor().advance_clock(Duration::from_secs(3));
    cx.run_until_parked();
    clipboard.on_remote_copy(&formats);
    clipboard.on_format_data_response(FormatDataResponse::new_unicode_string("unrelated"));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| app.read_from_clipboard().unwrap().text())
            .as_deref(),
        Some("physical")
    );
}

#[gpui::test]
fn cancelling_retry_preserves_temporary_desktop_and_replacement_keeps_its_slot(
    cx: &mut TestAppContext,
) {
    let (view, cx) = cx.add_window_view(manager);
    // Keep the handshake pending locally so the retry runs the real UI path.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let profile = rdp::Profile::new(None, &address, "alice", "temp", "").unwrap();
    let desk = Resource::Rdp(Arc::new(profile));
    let other = Resource::Rdp(Arc::new(
        rdp::Profile::new(None, "other", "bob", "", "").unwrap(),
    ));
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            let (handle, _) = session::ConsoleHandle::channel();
            *handle.failure.lock().unwrap() = Some("lost connection".into());
            s.attach_console(1, desk.clone(), handle);
            s.attach_console(2, other.clone(), session::ConsoleHandle::channel().0);
            assert!(s.end_session(1));
            cx.notify();
        })
    });
    cx.run_until_parked();
    let retry = cx.debug_bounds("rdp-retry").unwrap().center();
    cx.simulate_click(retry, Default::default());
    assert!(cx.debug_bounds("rdp-connect").is_some());
    assert!(cx.debug_bounds("rdp-remove").is_none());
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("rdp-retry").is_some());
    cx.update(|_, app| {
        view.update(app, |s, _| {
            assert_eq!(s.tabs.len(), 2);
            let current = s.active_tab().unwrap();
            assert!(current.id == desk);
            assert_eq!(current.disconnected.as_deref(), Some("lost connection"));
            s.next_session = 2;
        })
    });
    cx.simulate_click(retry, Default::default());
    cx.simulate_keystrokes("f i x t u r e enter");
    cx.update(|_, app| {
        view.update(app, |s, _| {
            assert!(matches!(s.overlay, Overlay::None));
            assert_eq!(s.tabs.len(), 2);
            assert!(s.tabs[1].id == other);
            assert!(matches!(&s.tabs[0].id, Resource::Rdp(p) if p.address == address && p.username == "alice"));
            assert!(!s.end_session(1));
            assert_eq!(s.active_tab().unwrap().serial, 3);
            assert!(s.active_tab().unwrap().disconnected.is_none());
            s.close_tab(&s.tabs[0].id.clone());
        })
    });
}

#[gpui::test]
fn disconnected_saved_profile_can_retry_but_in_progress_edits_stay_edits(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    let profile = rdp::Profile::new(None, "pc", "alice", "saved", "").unwrap();
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            s.rdp.items.push(profile.clone());
            s.attach_console(
                1,
                Resource::Rdp(Arc::new(profile.clone())),
                session::ConsoleHandle::channel().0,
            );
            s.open_rdp(Some(&profile), None, w, cx);
        })
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("rdp-save").is_some());
    assert!(cx.debug_bounds("rdp-connect").is_none());
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            assert!(s.end_session(1));
            cx.notify();
        })
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("rdp-connect").is_none());
    cx.simulate_keystrokes("escape cmd-p s a v e d enter");
    assert!(cx.debug_bounds("rdp-connect").is_some());
    assert!(cx.debug_bounds("rdp-remove").is_some());
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("rdp-retry").is_some());
}

#[gpui::test]
fn fullscreen_toolbar_does_not_capture_drags_or_leak_clicks(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    let (handle, mut inputs) = session::ConsoleHandle::channel();
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            s.attach_console(1, resource("demo"), handle);
            let viewport = w.viewport_size();
            let frame = image::Frame::new(image::RgbaImage::new(
                f32::from(viewport.width) as u32,
                f32::from(viewport.height) as u32,
            ));
            s.tabs[0].frame = Some(Arc::new(RenderImage::new(smallvec::smallvec![frame])));
            s.attach_console(2, resource("other"), session::ConsoleHandle::channel().0);
            cx.notify();
        })
    });
    cx.run_until_parked();
    let original = cx.update(|_, app| view.read(app).console_layout.get().unwrap().bounds);
    let enter = cx.debug_bounds("toggle-fullscreen").unwrap().center();
    cx.simulate_click(enter, Default::default());
    let viewport = cx.update(|w, app| {
        assert!(w.is_fullscreen());
        let size = w.viewport_size();
        let bounds = view.read(app).console_layout.get().unwrap().bounds;
        assert_eq!(bounds.size, size);
        size
    });
    assert!(cx.debug_bounds("fullscreen-toolbar").is_some());
    cx.executor().advance_clock(Duration::from_secs(3));
    cx.run_until_parked();
    assert!(!cx.update(|_, app| view.read(app).fullscreen.visible));

    let edge = point(viewport.width / 2., px(5.));
    let center = point(viewport.width / 2., viewport.height / 2.);
    cx.simulate_mouse_down(center, MouseButton::Left, Default::default());
    cx.simulate_mouse_move(edge, MouseButton::Left, Default::default());
    assert!(!cx.update(|_, app| view.read(app).fullscreen.visible));
    cx.simulate_mouse_up(edge, MouseButton::Left, Default::default());
    let mut pressed = false;
    let mut released = false;
    while let Ok(input) = inputs.try_recv() {
        if let InputEvent::MouseButton { pressed: down, .. } = input {
            if down {
                pressed = true;
            } else {
                released = true;
            }
        }
    }
    assert!(pressed && released);
    cx.simulate_mouse_move(edge, None, Default::default());
    let copy = cx.debug_bounds("fullscreen-copy").unwrap().center();
    cx.simulate_mouse_move(copy, None, Default::default());
    cx.executor().advance_clock(Duration::from_secs(3));
    cx.run_until_parked();
    assert!(cx.update(|_, app| view.read(app).fullscreen.visible));
    cx.simulate_click(copy, Default::default());
    assert!(cx.update(|_, app| matches!(
        app.read_from_clipboard().unwrap().entries(),
        [gpui::ClipboardEntry::Image(_)]
    )));
    assert!(inputs.try_recv().is_err(), "toolbar leaked pointer input");
    let cad = cx.debug_bounds("fullscreen-cad").unwrap().center();
    cx.simulate_click(cad, Default::default());
    for expected in [0x1d, 0x38, 0xe053] {
        assert!(matches!(inputs.try_recv(), Ok(InputEvent::KeyPress(key)) if key == expected));
    }
    for expected in [0xe053, 0x38, 0x1d] {
        assert!(matches!(inputs.try_recv(), Ok(InputEvent::KeyRelease(key)) if key == expected));
    }
    assert!(inputs.try_recv().is_err());
    cx.simulate_mouse_move(center, None, Default::default());
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert!(!cx.update(|_, app| view.read(app).fullscreen.visible));
    cx.simulate_keystrokes("cmd-b");
    let tabs = cx.debug_bounds("fullscreen-tabs").unwrap().center();
    cx.simulate_click(tabs, Default::default());
    let other = cx.debug_bounds("fullscreen-tab-2").unwrap().center();
    cx.simulate_click(other, Default::default());
    assert_eq!(
        cx.update(|_, app| view.read(app).active_tab().unwrap().serial),
        2
    );
    cx.simulate_keystrokes("cmd-1 cmd-b");
    let exit = cx.debug_bounds("fullscreen-exit").unwrap().center();
    cx.simulate_click(exit, Default::default());
    cx.update(|w, app| {
        assert!(!w.is_fullscreen());
        let state = view.read(app);
        assert!(state.sidebar_visible);
        assert_eq!(state.console_layout.get().unwrap().bounds, original);
    });
}

#[gpui::test]
fn fullscreen_rdp_resolution_is_temporary_and_menu_dismissal_consumes_input(
    cx: &mut TestAppContext,
) {
    let (view, cx) = cx.add_window_view(manager);
    let (resize, sizes) = tokio::sync::watch::channel(None);
    let (input, _) = ironrdp_client::rdp::RdpInputSender::channel(4);
    let (handle, mut inputs) = session::ConsoleHandle::channel();
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            let profile = rdp::Profile::new(None, "pc", "alice", "", "").unwrap();
            s.attach_console(1, Resource::Rdp(Arc::new(profile)), handle);
            let tab = s.active_tab_mut().unwrap();
            tab.rdp = Some(rdp_session::Control {
                resize: Some(resize),
                clipboard: rdp_clipboard::Clipboard::new(input),
            });
            let frame = image::Frame::new(image::RgbaImage::new(320, 200));
            tab.frame = Some(Arc::new(RenderImage::new(smallvec::smallvec![frame])));
            cx.notify();
        })
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-b");
    let initial = sizes.borrow().unwrap();
    cx.simulate_keystrokes("ctrl-cmd-f");
    assert!(cx.update(|w, _| w.is_fullscreen()));
    assert_eq!(
        *sizes.borrow(),
        cx.update(|w, _| rdp_session::Display::fit(w.viewport_size(), 1.))
    );
    let size = cx.debug_bounds("fullscreen-size").unwrap().center();
    cx.simulate_click(size, Default::default());
    cx.simulate_keystrokes("a escape");
    assert!(cx.update(|_, app| matches!(view.read(app).overlay, Overlay::None)));
    assert!(inputs.try_recv().is_err());
    cx.simulate_keystrokes("cmd-b");
    cx.simulate_click(size, Default::default());
    let center =
        cx.update(|w, _| point(w.viewport_size().width / 2., w.viewport_size().height / 2.));
    cx.simulate_click(center, Default::default());
    assert!(cx.update(|_, app| matches!(view.read(app).overlay, Overlay::None)));
    assert!(inputs.try_recv().is_err());
    cx.simulate_keystrokes("cmd-b");
    cx.simulate_click(size, Default::default());
    let hd = cx.debug_bounds("fullscreen-size-hd").unwrap().center();
    cx.simulate_click(hd, Default::default());
    assert!(cx.update(|_, app| view.read(app).tabs[0].hidpi));
    cx.simulate_keystrokes("cmd-b");
    cx.simulate_click(size, Default::default());
    let fixed = cx.debug_bounds("fullscreen-size-1080").unwrap().center();
    cx.simulate_click(fixed, Default::default());
    assert_eq!(
        *sizes.borrow(),
        Some(rdp_session::Display::standard((1920, 1080)))
    );
    assert!(inputs.try_recv().is_err());
    cx.simulate_keystrokes("escape");
    assert!(matches!(inputs.try_recv(), Ok(InputEvent::KeyPress(1))));
    cx.simulate_keystrokes("ctrl-cmd-f");
    assert_eq!(
        *sizes.borrow(),
        cx.update(|w, _| rdp_session::Display::fit(
            gpui::size(px(f32::from(initial.size.0)), px(f32::from(initial.size.1))),
            w.scale_factor()
        ))
    );
    cx.update(|w, app| {
        assert!(!w.is_fullscreen());
        assert!(!view.read(app).sidebar_visible);
        assert!(view.read(app).tabs[0].fullscreen_size.is_none());
    });
    cx.simulate_keystrokes("ctrl-cmd-f");
    let size = cx.debug_bounds("fullscreen-size").unwrap().center();
    cx.simulate_click(size, Default::default());
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            assert!(matches!(s.overlay, Overlay::Fullscreen(_)));
            s.tabs[0].rdp.as_mut().unwrap().resize = None;
            cx.notify();
        })
    });
    cx.run_until_parked();
    assert!(cx.update(|_, app| matches!(view.read(app).overlay, Overlay::None)));
    cx.simulate_keystrokes("cmd-w");
    assert!(!cx.update(|_, app| view.read(app).fullscreen.visible));
    assert!(cx.debug_bounds("toggle-fullscreen").is_some());
}

#[gpui::test]
fn rdp_reconnect_releases_input_and_cancel_rejects_late_frames(cx: &mut TestAppContext) {
    use rdp_session::{EventNotice as Notice, Quality};
    let (view, cx) = cx.add_window_view(manager);
    let (handle, mut input) = session::ConsoleHandle::channel();
    let frame = || {
        let pixels = image::Frame::new(image::RgbaImage::new(320, 200));
        Notice::Frame(Arc::new(RenderImage::new(smallvec::smallvec![pixels])))
    };
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            let profile = rdp::Profile::new(None, "pc", "alice", "", "").unwrap();
            s.attach_console(1, Resource::Rdp(Arc::new(profile)), handle);
            let (sender, _) = ironrdp_client::rdp::RdpInputSender::channel(4);
            s.tabs[0].rdp = Some(rdp_session::Control {
                resize: None,
                clipboard: rdp_clipboard::Clipboard::new(sender),
            });
            assert!(s.apply_rdp_event(1, frame(), w, cx));
            s.forward_key(0x1d, true);
            let quality = Quality {
                fps: Some(20),
                rtt_ms: Some(42),
                bandwidth_kbps: None,
            };
            assert!(s.apply_rdp_event(1, Notice::Quality(quality), w, cx));
            assert!(s.pressed_keys.contains(&0x1d));
            assert_eq!(s.tabs[0].quality, quality);
            assert!(s.apply_rdp_event(1, Notice::Reconnecting(2), w, cx));
            assert!(s.pressed_keys.is_empty());
            assert!(s.tabs[0].frame.is_none());
            assert_eq!(s.tabs[0].quality, Quality::default());
            s.forward_key(0x30, true);
            s.sync_capslock(gpui::Capslock { on: true });
            assert!(s.apply_rdp_event(1, frame(), w, cx));
            assert!(s.tabs[0].reconnecting.is_none());
            assert!(s.tabs[0].frame.is_some());
            s.attach_console(2, resource("other"), session::ConsoleHandle::channel().0);
            s.set_active(Some(resource("other")));
            s.forward_key(0x2a, true);
            assert!(s.apply_rdp_event(1, Notice::Reconnecting(2), w, cx));
            assert!(s.pressed_keys.contains(&0x2a));
            assert_eq!(s.active_tab().unwrap().serial, 2);
        })
    });
    assert!(matches!(input.try_recv(), Ok(InputEvent::KeyPress(0x1d))));
    assert!(matches!(input.try_recv(), Ok(InputEvent::KeyRelease(0x1d))));
    assert!(input.try_recv().is_err());
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-1");
    let cancel = cx.debug_bounds("rdp-cancel-resume").unwrap().center();
    cx.simulate_click(cancel, Default::default());
    assert!(matches!(input.try_recv(), Ok(InputEvent::Shutdown)));
    assert!(cx.debug_bounds("rdp-retry").is_some());
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            assert!(!s.apply_rdp_event(1, frame(), w, cx));
            assert!(!s.end_session(1));
            assert_eq!(s.tabs[0].disconnected.as_deref(), Some("已取消自动重连"));
            assert!(s.tabs[0].frame.is_none());
        })
    });
}

#[gpui::test]
fn rdp_sidebar_favorites_and_history_follow_successful_saved_sessions(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rdp.json");
    let (view, cx) = cx.add_window_view(manager);
    let first =
        rdp::Profile::new(Some(uuid::Uuid::nil()), "first", "alice", "home", "work").unwrap();
    let second = rdp::Profile::new(None, "second", "bob", "home", "work").unwrap();
    let star = "favorite-00000000-0000-0000-0000-000000000000";
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.rdp = rdp::RdpProvider::open(Some(path.clone()));
            s.rdp.update(first.clone(), false).unwrap();
            s.rdp.update(second.clone(), false).unwrap();
            s.rebuild_sidebar();
            cx.notify();
        })
    });
    cx.run_until_parked();
    let pos = cx.debug_bounds(star).unwrap().center();
    cx.simulate_click(pos, Default::default());
    cx.run_until_parked();
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            assert!(matches!(s.overlay, Overlay::None));
            assert!(matches!(&s.nav.rows[0].choice.id, Resource::Rdp(p) if p.id==first.id));
            assert_eq!(s.nav.rows.len(), 3);
            s.filter = "bob".into();
            s.rebuild_sidebar();
            assert_eq!(s.nav.rows.len(), 1);
            assert!(matches!(&s.nav.rows[0].choice.id, Resource::Rdp(p) if p.id==second.id));
            s.filter.clear();
            s.set_vms(
                (0..15)
                    .map(|i| Vm {
                        id: id(&format!("win-{i}")),
                        state: incus::Status::Running,
                        location: "".into(),
                    })
                    .collect(),
            );
            s.open_palette(w, cx);
            let choices = &s.overlay.palette().unwrap().rows;
            assert!(matches!(&choices[0].id,Resource::Rdp(p) if p.id==first.id));
            s.dismiss_overlay(w);
            let temporary = rdp::Profile::new(None, "temp", "t", "", "").unwrap();
            for (serial, profile) in [(1, first.clone()), (2, temporary), (3, second.clone())] {
                s.wanted = Some(serial);
                s.attach_console(
                    serial,
                    Resource::Rdp(Arc::new(profile)),
                    session::ConsoleHandle::channel().0,
                );
                let (sender, _) = ironrdp_client::rdp::RdpInputSender::channel(4);
                s.active_tab_mut().unwrap().rdp = Some(rdp_session::Control {
                    resize: None,
                    clipboard: rdp_clipboard::Clipboard::new(sender),
                });
                if serial == 1 {
                    assert!(s.end_session(serial));
                    continue;
                }
                let image = image::Frame::new(image::RgbaImage::new(16, 16));
                let event = rdp_session::EventNotice::Frame(Arc::new(RenderImage::new(
                    smallvec::smallvec![image],
                )));
                assert!(s.apply_rdp_event(serial, event, w, cx));
            }
        })
    });
    cx.run_until_parked();
    cx.update(|_, app| {
        let s = view.read(app);
        assert_eq!(s.nav.activity.recent, vec![navigation::Key::Rdp(second.id)]);
        assert!(matches!(&s.nav.rows[0].choice.id, Resource::Rdp(p) if p.id==first.id));
    });
    for answer in ["取消", "清空"] {
        click_ui(cx, "sidebar-settings");
        let clear = cx.debug_bounds("nav-clear-recent").unwrap().center();
        cx.simulate_click(clear, Default::default());
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();
        let stored = rdp::RdpProvider::open(Some(path.clone()));
        let activity = navigation::Activity::load(&path, &stored.items).unwrap();
        assert_eq!(activity.recent.is_empty(), answer == "清空");
        assert!(activity.favorites.contains(&navigation::Key::Rdp(first.id)));
        assert_eq!(stored.items.len(), 2);
    }
    assert_eq!(cx.update(|_, app| view.read(app).tabs.len()), 3);
}

#[gpui::test]
fn split_routes_only_to_focused_guest_and_releases_drags(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    let (a, mut left) = session::ConsoleHandle::channel();
    let (b, mut right) = session::ConsoleHandle::channel();
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.attach_console(1, resource("left"), a);
            s.attach_console(2, resource("right"), b);
            for t in &mut s.tabs {
                let frame = image::Frame::new(image::RgbaImage::new(100, 100));
                t.frame = Some(Arc::new(RenderImage::new(smallvec::smallvec![frame])));
            }
            s.attach_console(3, resource("other"), session::ConsoleHandle::channel().0);
            cx.notify();
        })
    });
    cx.run_until_parked();
    let toggle = cx.debug_bounds("toggle-split").unwrap().center();
    cx.simulate_click(toggle, Default::default());
    let l = cx.debug_bounds("screen-1").unwrap();
    let r = cx.debug_bounds("screen-2").unwrap();
    assert!(l.right() <= r.left() && l.size.width > px(50.));
    assert_eq!(l.size, r.size);
    cx.update(|_, app| {
        let s = view.read(app);
        assert_eq!(s.split, Some([1, 2]));
        assert!(s.tabs[0].handle.budget.is_visible());
        assert!(s.tabs[1].handle.budget.is_visible());
        assert!(!s.tabs[2].handle.budget.is_visible());
    });
    cx.simulate_mouse_down(l.center(), MouseButton::Left, Default::default());
    cx.simulate_mouse_move(r.center(), MouseButton::Left, Default::default());
    cx.simulate_mouse_up(r.center(), MouseButton::Left, Default::default());
    let mut buttons = Vec::new();
    while let Ok(input) = left.try_recv() {
        if let InputEvent::MouseButton { pressed, .. } = input {
            buttons.push(pressed)
        }
    }
    assert_eq!(buttons, vec![true, false]);
    assert!(right.try_recv().is_err());
    cx.simulate_click(r.center(), Default::default());
    assert!(right.try_recv().is_err());
    assert_eq!(cx.debug_bounds("screen-2").unwrap(), r);
    cx.simulate_click(r.center(), Default::default());
    assert!(matches!(
        right.try_recv(),
        Ok(InputEvent::MouseMotion { x: 50, y: 50 })
    ));
    assert!(matches!(
        right.try_recv(),
        Ok(InputEvent::MouseButton { pressed: true, .. })
    ));
    assert!(matches!(
        right.try_recv(),
        Ok(InputEvent::MouseButton { pressed: false, .. })
    ));
    cx.simulate_keystrokes("a");
    assert!(matches!(right.try_recv(), Ok(InputEvent::KeyPress(_))));
    assert!(left.try_recv().is_err());
    cx.simulate_keystrokes("cmd-3");
    cx.update(|_, app| {
        let s = view.read(app);
        assert_eq!(s.split, Some([1, 3]));
        assert!(!s.tabs[1].handle.budget.is_visible());
    });
    cx.simulate_keystrokes("cmd-w");
    cx.update(|_, app| {
        let s = view.read(app);
        assert_eq!(s.split, None);
        assert_eq!(s.active_tab().unwrap().serial, 1);
    });
    cx.simulate_keystrokes("cmd-d cmd-d");
    assert!(cx.update(|_, app| view.read(app).split.is_none()));
}

#[gpui::test]
fn mouse_input_waits_for_the_displayed_session_and_resolution(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    let frame = |width| {
        Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(
            image::RgbaImage::new(width, 100)
        )]))
    };
    let (second, mut inputs) = session::ConsoleHandle::channel();
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.attach_console(1, resource("one"), session::ConsoleHandle::channel().0);
            s.attach_console(2, resource("two"), second);
            for tab in &mut s.tabs {
                tab.frame = Some(frame(100));
            }
            cx.notify();
        });
    });
    cx.run_until_parked();
    let center = cx.debug_bounds("screen-1").unwrap().center();
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.set_active(Some(resource("two")));
            assert!(!s.send_mouse_motion(center));
            cx.notify();
        });
    });
    cx.run_until_parked();
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.active_tab_mut().unwrap().frame = Some(frame(200));
            assert!(!s.send_mouse_motion(center));
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(inputs.try_recv().is_err());
    assert!(cx.update(|_, app| view.read(app).send_mouse_motion(center)));
    assert!(matches!(
        inputs.try_recv(),
        Ok(InputEvent::MouseMotion { x: 100, y: 50 })
    ));
}

#[gpui::test]
fn titlebar_controls_consume_double_clicks(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            for (serial, name) in [(1, "one"), (2, "two")] {
                s.attach_console(serial, resource(name), session::ConsoleHandle::channel().0);
            }
            cx.notify();
        });
    });
    cx.run_until_parked();
    // The test platform deliberately panics on zoom. A press that bubbles
    // through any of these controls would accidentally zoom a native window.
    for control in ["tab-2", "toggle-sidebar"] {
        let position = cx.debug_bounds(control).unwrap().center();
        cx.simulate_event(gpui::MouseDownEvent {
            button: MouseButton::Left,
            position,
            click_count: 2,
            modifiers: Default::default(),
            first_mouse: false,
        });
        cx.simulate_mouse_up(position, MouseButton::Left, Default::default());
    }
    cx.update(|_, app| {
        let s = view.read(app);
        assert_eq!(s.active_tab().unwrap().serial, 2);
        assert!(!s.sidebar_visible);
    });
}

#[gpui::test]
fn drag_moves_one_tab_across_projects_and_keeps_split_stable(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            for (serial, name) in [(1, "first"), (2, "second"), (3, "third"), (4, "fourth")] {
                let mut vm = id(name);
                if serial > 2 {
                    vm.project = "team".into();
                }
                s.attach_console(
                    serial,
                    s.incus_resource(&vm),
                    session::ConsoleHandle::channel().0,
                );
            }
            s.toggle_split(w, cx);
        })
    });
    cx.run_until_parked();
    let start = cx.debug_bounds("tab-1").unwrap().center();
    let end = cx.debug_bounds("tab-2").unwrap().center();
    cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
    cx.simulate_mouse_move(
        start + point(px(10.), px(0.)),
        MouseButton::Left,
        Default::default(),
    );
    cx.simulate_mouse_move(end, MouseButton::Left, Default::default());
    cx.simulate_mouse_up(end, MouseButton::Left, Default::default());
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            let order = |s: &Workspace| s.tabs.iter().map(|t| t.serial).collect::<Vec<_>>();
            assert_eq!(order(s), vec![2, 1, 3, 4]);
            s.reorder_tab(2, 4);
            assert_eq!(order(s), vec![1, 3, 4, 2]);
            s.reorder_tab(1, 3);
            s.reorder_tab(2, 99);
            assert_eq!(order(s), vec![3, 1, 4, 2]);
            assert_eq!(s.split, Some([1, 2]));
            assert_eq!(s.active_tab().unwrap().serial, 1);
            cx.notify();
        })
    });
    cx.run_until_parked();
    let target = cx.debug_bounds("tab-2").unwrap().center();
    cx.simulate_click(target, Default::default());
    assert_eq!(
        cx.update(|_, app| view.read(app).active_tab().unwrap().serial),
        2
    );
}

#[gpui::test]
fn workspace_restores_saved_tabs_without_connecting(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rdp.json");
    let file = dir.path().join("workspace.json");
    let saved = rdp::Profile::new(None, "internal", "alice", "saved", "work").unwrap();
    let temp = rdp::Profile::new(None, "temporary", "bob", "tmp", "work").unwrap();
    let (view, cx) = cx.add_window_view(manager);
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            s.rdp = rdp::RdpProvider::open(Some(path.clone()));
            s.rdp.update(saved.clone(), false).unwrap();
            s.restore_workspace(true);
            s.attach_console(
                1,
                Resource::Rdp(Arc::new(temp)),
                session::ConsoleHandle::channel().0,
            );
            s.attach_console(
                2,
                Resource::Rdp(Arc::new(saved.clone())),
                session::ConsoleHandle::channel().0,
            );
            s.attach_console(3, resource("demo"), session::ConsoleHandle::channel().0);
            s.set_active(Some(s.tabs[1].id.clone()));
            s.toggle_split(w, cx);
            s.sidebar_visible = false;
            s.save_workspace();
        })
    });
    let data = std::fs::read_to_string(&file).unwrap();
    for field in [
        "internal",
        "alice",
        "bob",
        "temporary",
        "unix://",
        "credential",
    ] {
        assert!(!data.contains(field));
    }
    let (other, cx) = cx.add_window_view(manager);
    cx.update(|_, app| {
        other.update(app, |s, cx| {
            s.rdp = rdp::RdpProvider::open(Some(path.clone()));
            s.restore_workspace(true);
            assert_eq!(s.tabs.len(), 2);
            assert!(
                s.tabs
                    .iter()
                    .all(|t| t.restored && t.disconnected.is_some() && t.rdp.is_none())
            );
            assert_eq!(s.split, Some([1, 2]));
            assert!(!s.sidebar_visible);
            assert!(s.connecting.is_empty() && s.wanted.is_none());
            assert_eq!(s.active_tab().unwrap().serial, 1);
            cx.notify();
        })
    });
    cx.run_until_parked();
    let retry = cx.debug_bounds("rdp-retry").unwrap().center();
    cx.simulate_click(retry, Default::default());
    assert!(cx.debug_bounds("rdp-connect").is_some());
    cx.simulate_keystrokes("escape");
    cx.update(|_, app| {
        other.update(app, |s, cx| {
            s.attach_console(3, resource("demo"), session::ConsoleHandle::channel().0);
            assert_eq!(s.tabs.len(), 2);
            assert_eq!(s.split, Some([1, 3]));
            assert!(s.tabs[1].handle.budget.is_visible());
            assert_eq!(s.active_tab().unwrap().serial, 1);
            s.close_tab(&resource("demo"));
            assert_eq!(s.split, None);
            s.rdp.update(saved.clone(), true).unwrap();
            cx.notify();
        })
    });
    let (last, cx) = cx.add_window_view(manager);
    cx.update(|_, app| {
        last.update(app, |s, _| {
            s.rdp = rdp::RdpProvider::open(Some(path.clone()));
            s.restore_workspace(true);
            assert_eq!(s.tabs.len(), 1);
            assert!(s.split.is_none() && s.active.as_ref() == Some(&resource("demo")));
            s.save_workspace();
        })
    });
    let changed = std::fs::read(&file).unwrap();
    cx.update(|_, app| other.update(app, |s, _| s.save_workspace()));
    assert_eq!(std::fs::read(&file).unwrap(), changed);
}

#[gpui::test]
fn workspace_keeps_saved_incus_tabs_when_remote_config_fails(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("workspace.json");
    let path = dir.path().join("rdp.json");
    let profile = rdp::Profile::new(None, "pc", "alice", "", "").unwrap();
    let (view, cx) = cx.add_window_view(manager);
    cx.update(|_, app| {
        view.update(app, |s, _| {
            s.rdp = rdp::RdpProvider::open(Some(path.clone()));
            s.rdp.update(profile.clone(), false).unwrap();
            s.restore_workspace(true);
            s.restore_tab(resource("demo"), None);
            s.restore_tab(Resource::Rdp(Arc::new(profile)), None);
            s.save_workspace();
        })
    });
    let saved = std::fs::read(&file).unwrap();
    let (other, cx) = cx.add_window_view(manager);
    cx.update(|_, app| {
        other.update(app, |s, _| {
            s.rdp = rdp::RdpProvider::open(Some(path));
            s.incus.remotes.clear();
            s.restore_workspace(false);
            assert_eq!(s.tabs.len(), 1);
            assert!(matches!(s.tabs[0].id, Resource::Rdp(_)) && s.tabs[0].restored);
            s.save_workspace();
        })
    });
    assert_eq!(std::fs::read(file).unwrap(), saved);
}

#[gpui::test]
fn workspace_skips_reassigned_remote_and_preserves_corruption(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("workspace.json");
    let (view, cx) = cx.add_window_view(manager);
    cx.update(|_, app| {
        view.update(app, |s, _| {
            s.rdp = rdp::RdpProvider::open(Some(dir.path().join("rdp.json")));
            s.restore_workspace(true);
            s.attach_console(1, resource("demo"), session::ConsoleHandle::channel().0);
            s.save_workspace();
            s.close_tab(&resource("demo"));
            s.incus.remotes[0].address = "https://different".into();
            s.restore_workspace(true);
            assert!(s.tabs.is_empty());
            std::fs::write(&file, b"{broken").unwrap();
            s.layout = None;
            s.restore_workspace(true);
            s.save_workspace();
            assert_eq!(std::fs::read(&file).unwrap(), b"{broken");
        })
    });
}

#[gpui::test]
fn workspace_retry_preserves_pane_and_rejects_late_session_events(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            let mut profile = rdp::Profile::new(None, "host", "alice", "office", "old").unwrap();
            let first = s.restore_tab(Resource::Rdp(Arc::new(profile.clone())), None);
            let second = s.restore_tab(resource("demo"), None);
            s.toggle_split(w, cx);
            profile.group = "new".into();
            let id = Resource::Rdp(Arc::new(profile));
            let edited = s.restore_tab(id.clone(), Some(first));
            assert_eq!(s.split, Some([edited, second]));
            assert_eq!(s.active_tab().unwrap().serial, edited);
            assert!(!s.end_session(first));
            s.next_session += 1;
            let attempt = s.next_session;
            s.wanted = Some(attempt);
            s.attach_or_replace_console(
                attempt,
                id,
                session::ConsoleHandle::channel().0,
                Some(edited),
            );
            assert_eq!(s.split, Some([attempt, second]));
            assert!(!s.end_session(edited));
            assert!(!s.active_tab().unwrap().restored);
            assert!(s.tabs.iter().all(|t| t.handle.budget.is_visible()));
            s.close_tab(&resource("demo"));
            assert!(s.split.is_none());
            s.toggle_split(w, cx);
            assert!(s.split.is_none());
        })
    });
}

#[gpui::test]
fn clipboard_file_confirmation_is_bound_to_one_desktop(cx: &mut TestAppContext) {
    use ironrdp_cliprdr::{
        backend::CliprdrBackend,
        pdu::{ClipboardFormat, ClipboardFormatId, ClipboardFormatName, FileDescriptor},
    };
    let (_client, mut clipboard) = rdp_clipboard::tests::fixture();
    clipboard.on_process_negotiated_capabilities(clipboard.client_capabilities());
    let (view, cx) = cx.add_window_view(manager);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.txt");
    std::fs::write(&path, "file").unwrap();
    cx.update(|w, app| {
        w.activate_window();
        view.update(app, |s, cx| {
            let profile = rdp::Profile::new(None, "pc", "alice", "", "").unwrap();
            s.attach_console(
                1,
                Resource::Rdp(Arc::new(profile)),
                session::ConsoleHandle::channel().0,
            );
            let tab = s.active_tab_mut().unwrap();
            tab.rdp = Some(rdp_session::Control {
                resize: None,
                clipboard: clipboard.clone(),
            });
            let frame = image::Frame::new(image::RgbaImage::new(1, 1));
            tab.frame = Some(Arc::new(RenderImage::new(smallvec::smallvec![frame])));
            s.attach_console(2, resource("other"), session::ConsoleHandle::channel().0);
            cx.notify();
        })
    });
    cx.run_until_parked();
    enum Interruption {
        None,
        OtherTab,
        SwitchBack,
        Reconnect,
        Wake,
        NativeSheet,
    }
    use Interruption::{NativeSheet, OtherTab, Reconnect, SwitchBack, Wake};
    for (answer, interruption) in [
        ("取消", Interruption::None),
        ("发送", OtherTab),
        ("发送", SwitchBack),
        ("发送", Reconnect),
        ("发送", Wake),
        ("发送", NativeSheet),
    ] {
        cx.update(|w, app| {
            view.update(app, |s, cx| {
                s.paste_local(1, rdp_clipboard::Local::Files(vec![path.clone()]), w, cx);
            })
        });
        cx.run_until_parked();
        let (title, detail) = cx.pending_prompt().unwrap();
        assert!(title.contains("alice") && detail.contains("sample.txt"));
        assert!(!clipboard.offering_files());
        use rdp_session::EventNotice;
        match interruption {
            Interruption::None => {}
            OtherTab => cx.simulate_keystrokes("cmd-2"),
            SwitchBack => cx.simulate_keystrokes("cmd-2 cmd-1"),
            NativeSheet => cx.update(|_, app| view.update(app, |s, _| s.release_on_blur())),
            Wake => cx.update(|w, app| {
                view.update(app, |s, cx| {
                    s.apply_rdp_event(1, EventNotice::Wake, w, cx);
                })
            }),
            Reconnect => cx.update(|w, app| {
                view.update(app, |s, cx| {
                    let frame = s.tabs[0].frame.clone().unwrap();
                    s.apply_rdp_event(1, EventNotice::Reconnecting(2), w, cx);
                    s.apply_rdp_event(1, EventNotice::Frame(frame), w, cx);
                })
            }),
        }
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();
        assert_eq!(
            clipboard.offering_files(),
            answer == "发送" && matches!(interruption, NativeSheet)
        );
        if matches!(interruption, OtherTab) {
            cx.simulate_keystrokes("cmd-1");
        }
    }
    clipboard.on_format_list_response(true);
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(180));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view.read(app).clipboard_progress),
        Some(rdp_clipboard::Progress::Sending { sent: 0, total: 4 })
    );
    let cancel = cx.debug_bounds("cancel-file-transfer").unwrap().center();
    cx.simulate_click(cancel, Default::default());
    cx.run_until_parked();
    assert!(!clipboard.offering_files());
    assert!(cx.update(|_, app| view.read(app).clipboard_progress.is_none()));
    // GPUI 0.2.2 retains old debug_bounds in its recycled frames.
    assert!(
        cx.update(|_, app| view.update(app, |s, cx| s.render_clipboard_progress(cx).is_none()))
    );
    let formats = [ClipboardFormat::new(ClipboardFormatId::new(0xc432))
        .with_name(ClipboardFormatName::FILE_LIST)];
    for cancel in [true, false] {
        cx.simulate_keystrokes("cmd-c");
        clipboard.on_remote_copy(&formats);
        clipboard.on_remote_file_list(&[FileDescriptor::new("large").with_file_size(4096)], None);
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, app| view.read(app).clipboard_progress),
            Some(rdp_clipboard::Progress::Receiving {
                received: 0,
                total: Some(4096)
            })
        );
        if cancel {
            let button = cx.debug_bounds("cancel-file-transfer").unwrap().center();
            cx.simulate_click(button, Default::default());
        } else {
            cx.simulate_keystrokes("cmd-2 cmd-1");
        }
        cx.run_until_parked();
        assert!(!clipboard.receiving());
        assert!(cx.update(|_, app| view.read(app).clipboard_progress.is_none()));
        // GPUI 0.2.2 retains old debug_bounds in its recycled frames.
        assert!(
            cx.update(|_, app| view.update(app, |s, cx| s.render_clipboard_progress(cx).is_none()))
        );
        assert!(cx.update(|_, app| view.read(app).clipboard_files.is_none()));
    }
    // Stalled data must release its buffer and allow another transfer.
    cx.simulate_keystrokes("cmd-c");
    clipboard.on_remote_copy(&formats);
    clipboard.on_remote_file_list(&[FileDescriptor::new("stalled").with_file_size(32)], None);
    cx.executor().advance_clock(Duration::from_secs(6));
    cx.run_until_parked();
    assert!(clipboard.receiving());
    cx.executor().advance_clock(Duration::from_secs(121));
    cx.run_until_parked();
    assert!(!clipboard.receiving());
    assert!(cx.update(|_, app| view.read(app).clipboard_progress.is_none()));
    cx.simulate_keystrokes("cmd-c");
    clipboard.on_remote_copy(&formats);
    clipboard.on_remote_file_list(&[FileDescriptor::new("empty.txt").with_file_size(0)], None);
    cx.run_until_parked();
    let staged =
        cx.update(|_, app| view.read(app).clipboard_files.as_ref().unwrap().paths[0].clone());
    assert!(staged.is_file());
}

#[gpui::test]
fn rdp_shortcuts_wheel_drag_and_wake_are_session_scoped(cx: &mut TestAppContext) {
    use rdp_session::EventNotice;
    let (view, cx) = cx.add_window_view(manager);
    let (handle, mut input) = session::ConsoleHandle::channel();
    let (sender, _) = ironrdp_client::rdp::RdpInputSender::channel(4);
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            let profile = rdp::Profile::new(None, "pc", "alice", "", "").unwrap();
            s.attach_console(1, Resource::Rdp(Arc::new(profile)), handle);
            s.tabs[0].rdp = Some(rdp_session::Control {
                resize: Some(tokio::sync::watch::channel(None).0),
                clipboard: rdp_clipboard::Clipboard::new(sender),
            });
            let frame = image::Frame::new(image::RgbaImage::new(320, 200));
            s.apply_rdp_event(
                1,
                EventNotice::Frame(Arc::new(RenderImage::new(smallvec::smallvec![frame]))),
                w,
                cx,
            );
        })
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("rdp-quality").is_some());
    for (key, code) in [
        ("cmd-a", 0x1e),
        ("cmd-s", 0x1f),
        ("cmd-z", 0x2c),
        ("cmd-y", 0x15),
        ("cmd-x", 0x2d),
    ] {
        cx.simulate_keystrokes(key);
        assert!(matches!(input.try_recv(), Ok(InputEvent::KeyPress(0x1d))));
        assert!(matches!(input.try_recv(),Ok(InputEvent::KeyPress(k)) if k==code));
        assert!(matches!(input.try_recv(),Ok(InputEvent::KeyRelease(k)) if k==code));
        assert!(matches!(input.try_recv(), Ok(InputEvent::KeyRelease(0x1d))));
    }
    cx.simulate_keystrokes("cmd-enter");
    assert!(matches!(input.try_recv(), Ok(InputEvent::KeyPress(0xe05b))));
    assert!(matches!(
        input.try_recv(),
        Ok(InputEvent::KeyRelease(0xe05b))
    ));
    let center = cx.debug_bounds("screen-1").unwrap().center();
    cx.simulate_mouse_down(center, MouseButton::Left, Default::default());
    cx.simulate_mouse_up(
        center + point(px(30.), px(0.)),
        MouseButton::Left,
        Default::default(),
    );
    assert!(matches!(
        input.try_recv(),
        Ok(InputEvent::MouseMotion { x: 160, .. })
    ));
    assert!(matches!(
        input.try_recv(),
        Ok(InputEvent::MouseButton { pressed: true, .. })
    ));
    assert!(matches!(input.try_recv(),Ok(InputEvent::MouseMotion{x,..}) if x>160));
    assert!(matches!(
        input.try_recv(),
        Ok(InputEvent::MouseButton { pressed: false, .. })
    ));
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            let scroll = gpui::ScrollWheelEvent {
                delta: gpui::ScrollDelta::Pixels(point(px(-SCROLL_NOTCH / 2.), px(0.))),
                ..Default::default()
            };
            s.send_mouse_scroll(&scroll);
            assert!(input.try_recv().is_err());
            s.send_mouse_scroll(&scroll);
            assert!(matches!(
                input.try_recv(),
                Ok(InputEvent::HorizontalScroll { right: true })
            ));
            s.forward_key(0x1d, true);
            s.send_ctrl_alt_del();
            assert!(s.pressed_keys.contains(&0x1d));
            for code in [0x1d, 0x38, 0xe053] {
                assert!(matches!(input.try_recv(),Ok(InputEvent::KeyPress(k)) if k == code));
            }
            for code in [0xe053, 0x38] {
                assert!(matches!(input.try_recv(),Ok(InputEvent::KeyRelease(k)) if k == code));
            }
            assert!(input.try_recv().is_err());
            s.apply_rdp_event(1, EventNotice::Wake, w, cx);
            assert!(matches!(input.try_recv(), Ok(InputEvent::KeyRelease(0x1d))));
            assert!(s.tabs[0].frame.is_some());
            s.apply_rdp_event(1, EventNotice::Reconnecting(2), w, cx);
            let generation = s.clipboard_generation;
            s.apply_rdp_event(1, EventNotice::Reconnecting(1), w, cx);
            assert_eq!(s.tabs[0].reconnecting, Some(1));
            assert_eq!(s.clipboard_generation, generation);
        })
    });
    cx.simulate_keystrokes("cmd-enter cmd-z");
    assert!(input.try_recv().is_err());
}

fn attach_dual_console(s: &mut Workspace, handle: session::ConsoleHandle) {
    let mut profile = rdp::Profile::new(None, "pc", "alice", "", "").unwrap();
    profile.dual_monitor = true;
    let (sender, _) = ironrdp_client::rdp::RdpInputSender::channel(4);
    s.attach_console(1, Resource::Rdp(Arc::new(profile)), handle);
    s.tabs[0].rdp = Some(rdp_session::Control {
        resize: None,
        clipboard: rdp_clipboard::Clipboard::new(sender),
    });
}

fn desktop_frame(width: u32) -> Arc<RenderImage> {
    let frame = image::Frame::new(image::RgbaImage::new(width, 1080));
    Arc::new(RenderImage::new(smallvec::smallvec![frame]))
}

#[gpui::test]
fn dual_monitor_requires_confirmation_and_closes_on_disconnect(cx: &mut TestAppContext) {
    use rdp_session::EventNotice;
    use ui::MonitorView;
    let (view, cx) = cx.add_window_view(manager);
    let (handle, mut input) = session::ConsoleHandle::channel();
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            attach_dual_console(s, handle);
            s.apply_rdp_event(1, EventNotice::Frame(desktop_frame(3840)), w, cx);
            assert!(!s.tabs[0].dual_ready());
            s.apply_rdp_event(1, EventNotice::DualMonitor(true), w, cx);
            assert!(s.tabs[0].dual_ready());
        })
    });
    cx.run_until_parked();
    let right = cx.debug_bounds("monitor-2").unwrap().center();
    cx.simulate_click(right, Default::default());
    cx.run_until_parked();
    let center = cx.debug_bounds("screen-1").unwrap().center();
    cx.update(|_, app| {
        let s = view.read(app);
        assert_eq!(s.tabs[0].monitor, MonitorView::Secondary);
        assert!(s.send_mouse_motion(center));
    });
    assert!(matches!(
        input.try_recv(),
        Ok(InputEvent::MouseMotion {
            x: 2879..=2880,
            y: 539..=540
        })
    ));
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            s.send_mouse_button(1, true);
            s.apply_rdp_event(1, EventNotice::DualMonitor(false), w, cx);
            assert_eq!(s.tabs[0].monitor, MonitorView::Both);
            assert!(!s.send_mouse_motion(center));
            assert!(matches!(
                input.try_recv(),
                Ok(InputEvent::MouseButton { pressed: true, .. })
            ));
            assert!(matches!(
                input.try_recv(),
                Ok(InputEvent::MouseButton { pressed: false, .. })
            ));
            s.apply_rdp_event(1, EventNotice::DualMonitor(true), w, cx);
        })
    });
    cx.run_until_parked();
    let detach = cx.debug_bounds("monitor-3").unwrap().center();
    cx.simulate_click(detach, Default::default());
    cx.run_until_parked();
    let companion = cx.update(|w, app| {
        app.windows()
            .into_iter()
            .find(|id| *id != w.window_handle())
            .unwrap()
    });
    let mut second = gpui::VisualTestContext::from_window(companion, &cx.cx);
    let center =
        second.update(|w, _| Bounds::new(point(px(0.), px(0.)), w.viewport_size()).center());
    for (direction, code) in [
        (gpui::NavigationDirection::Back, scancode::SPICE_BUTTON_SIDE),
        (
            gpui::NavigationDirection::Forward,
            scancode::SPICE_BUTTON_EXTRA,
        ),
    ] {
        let button = MouseButton::Navigate(direction);
        second.simulate_mouse_down(center, button, Default::default());
        second.simulate_mouse_up(center, button, Default::default());
        for down in [true, false] {
            assert!(matches!(
                input.try_recv(),
                Ok(InputEvent::MouseMotion { .. })
            ));
            assert!(
                matches!(input.try_recv(), Ok(InputEvent::MouseButton {button, pressed}) if button == code && pressed == down)
            );
        }
    }
    second.simulate_mouse_down(center, MouseButton::Left, Default::default());
    assert!(matches!(
        input.try_recv(),
        Ok(InputEvent::MouseMotion {
            x: 2879..=2880,
            y: 539..=540
        })
    ));
    assert!(matches!(
        input.try_recv(),
        Ok(InputEvent::MouseButton { pressed: true, .. })
    ));
    second.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    assert!(matches!(
        input.try_recv(),
        Ok(InputEvent::MouseButton { pressed: false, .. })
    ));
    assert_eq!(cx.update(|_, app| app.windows().len()), 1);
    assert_eq!(
        cx.update(|_, app| view.read(app).tabs[0].monitor),
        MonitorView::Both
    );
    cx.simulate_click(detach, Default::default());
    cx.run_until_parked();
    cx.update(|w, app| {
        assert_eq!(app.windows().len(), 2);
        view.update(app, |s, cx| {
            assert!(s.tabs[0].monitor.detached());
            s.apply_rdp_event(1, EventNotice::Reconnecting(2), w, cx);
            assert_eq!(s.tabs[0].monitor, MonitorView::Both);
            assert!(!s.tabs[0].dual_ready());
        });
    });
    cx.run_until_parked();
    assert_eq!(cx.update(|_, app| app.windows().len()), 1);
}

#[gpui::test]
fn session_audio_buttons_follow_the_active_console(cx: &mut TestAppContext) {
    use audio::{AudioStatus, Monitor};
    let (view, cx) = cx.add_window_view(manager);
    let spice = Monitor::spice();
    let rdp = Monitor::default();
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            let profile = rdp::Profile::new(None, "pc", "alice", "", "").unwrap();
            let frame = image::Frame::new(image::RgbaImage::new(320, 200));
            let frame = Arc::new(RenderImage::new(smallvec::smallvec![frame]));
            for (serial, id, monitor) in [
                (1, resource("demo"), spice.clone()),
                (2, Resource::Rdp(Arc::new(profile)), rdp.clone()),
            ] {
                let (mut handle, _) = session::ConsoleHandle::channel();
                handle.audio = monitor;
                s.attach_console(serial, id, handle);
                s.tabs
                    .iter_mut()
                    .find(|t| t.serial == serial)
                    .unwrap()
                    .frame = Some(frame.clone());
            }
            cx.notify();
        })
    });
    cx.run_until_parked();
    let click = |cx: &mut gpui::VisualTestContext| {
        let button = cx.debug_bounds("session-audio").unwrap().center();
        cx.simulate_click(button, Default::default());
        cx.run_until_parked();
    };
    click(cx);
    assert_eq!(spice.status(), AudioStatus::NoChannel);
    assert!(cx.update(|_, app| {
        view.read(app)
            .messages
            .iter()
            .any(|m| m.text.contains("虚拟声卡"))
    }));
    spice.reset(AudioStatus::Idle);
    click(cx);
    assert!(spice.audible());
    cx.simulate_keystrokes("cmd-2");
    click(cx);
    assert_eq!(rdp.status(), AudioStatus::LocalMute);
    assert!(spice.audible());
    cx.simulate_keystrokes("cmd-1");
    let enter = cx.debug_bounds("toggle-fullscreen").unwrap().center();
    cx.simulate_click(enter, Default::default());
    click(cx);
    assert_eq!(spice.status(), AudioStatus::LocalMute);
    assert_eq!(rdp.status(), AudioStatus::LocalMute);
}

#[gpui::test]
fn dual_layout_may_arrive_after_the_frame_and_expires_on_size_change(cx: &mut TestAppContext) {
    use rdp_session::EventNotice::{DualMonitor, Frame};
    let (view, cx) = cx.add_window_view(manager);
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            attach_dual_console(s, session::ConsoleHandle::channel().0);
            let full = desktop_frame(3840);
            s.apply_rdp_event(1, Frame(full.clone()), w, cx);
            assert!(s.messages.is_empty(), "a pending layout is not a rejection");
            s.apply_rdp_event(1, DualMonitor(true), w, cx);
            assert!(s.tabs[0].dual_ready());
            s.tabs[0].monitor = ui::MonitorView::Secondary;
            s.apply_rdp_event(1, Frame(desktop_frame(1920)), w, cx);
            assert_eq!(s.tabs[0].monitor, ui::MonitorView::Both);
            s.apply_rdp_event(1, Frame(full.clone()), w, cx);
            assert!(
                !s.tabs[0].dual_ready(),
                "size alone cannot confirm two monitors"
            );
            s.apply_rdp_event(1, DualMonitor(true), w, cx);
            assert!(s.tabs[0].dual_ready());
            // A cookie reconnect can restore the same layout without resending it.
            s.apply_rdp_event(1, rdp_session::EventNotice::Reconnecting(1), w, cx);
            s.apply_rdp_event(1, Frame(full.clone()), w, cx);
            assert!(s.tabs[0].dual_ready());
            s.apply_rdp_event(1, rdp_session::EventNotice::Reconnecting(1), w, cx);
            s.apply_rdp_event(1, Frame(desktop_frame(1920)), w, cx);
            s.apply_rdp_event(1, Frame(full), w, cx);
            assert!(!s.tabs[0].dual_ready());
        })
    });
}

#[gpui::test]
fn settings_capture_stays_local_and_saved_actions_follow_the_new_keys(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (view, cx) = cx.add_window_view(manager);
    let (handle, mut inputs) = session::ConsoleHandle::channel();
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.rdp = rdp::RdpProvider::open(Some(dir.path().join("rdp.json")));
            s.attach_console(1, resource("demo"), handle);
            s.tabs[0].frame = Some(desktop_frame(1920));
            cx.notify();
        })
    });
    let click = |cx: &mut gpui::VisualTestContext, name: &'static str| {
        let pos = cx
            .debug_bounds(name)
            .unwrap_or_else(|| panic!("{name} missing"))
            .center();
        cx.simulate_click(pos, Default::default());
        cx.run_until_parked();
    };
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-i");
    assert!(cx.debug_bounds("tools-panel").is_some());
    click(cx, "tools-keys");
    click(cx, "binding-0");
    cx.simulate_keystrokes("cmd-v k cmd-shift-k");
    click(cx, "keys-save");
    assert!(inputs.try_recv().is_err());
    assert!(dir.path().join("shortcuts.json").exists());
    cx.simulate_keystrokes("cmd-n");
    assert!(cx.debug_bounds("rdp-connect").is_none());
    cx.simulate_keystrokes("cmd-shift-k");
    assert!(cx.debug_bounds("rdp-connect").is_some());
    cx.simulate_keystrokes("escape cmd-,");
    click(cx, "keys-reset");
    click(cx, "keys-save");
    cx.simulate_keystrokes("cmd-n");
    assert!(cx.debug_bounds("rdp-connect").is_some());
    assert!(inputs.try_recv().is_err());
}

#[gpui::test]
fn vm_menu_offers_rdp_and_vnc_without_starting_a_console(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.incus.vms[0].state = incus::Status::Running;
            s.rebuild_sidebar();
            cx.notify();
        })
    });
    cx.run_until_parked();
    let pos = cx
        .debug_bounds("vm-incus-4:mock-4:testdemo")
        .unwrap()
        .center();
    for (item, connect) in [("menu-rdp", "rdp-connect"), ("menu-vnc", "vnc-connect")] {
        cx.simulate_mouse_down(pos, MouseButton::Right, Default::default());
        cx.run_until_parked();
        let menu = cx.debug_bounds(item).unwrap().center();
        cx.simulate_click(menu, Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds(connect).is_some());
        cx.update(|_, app| {
            let s = view.read(app);
            assert!(s.tabs.is_empty() && s.connecting.is_empty());
        });
        cx.simulate_keystrokes("escape");
    }
}

#[gpui::test]
fn all_servers_use_distinct_vm_keys_and_scope_the_palette(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            let second: SharedString = "lab".into();
            let remote = Arc::new(Remote::Local("/nonexistent-inm-test-socket".into()));
            s.inventory
                .others
                .insert(second.clone(), Ok((remote, s.incus.vms.clone())));
            s.inventory
                .others
                .insert("offline".into(), Err("offline".into()));
            s.rebuild_sidebar();
            assert_eq!(s.nav.rows.len(), 2);
            assert_ne!(s.nav.rows[0].hint, s.nav.rows[1].hint);
            s.open_palette(w, cx);
            let hits = &s.overlay.palette().unwrap().rows;
            assert_eq!(hits.len(), 2);
            assert_ne!(hits[0].id.element_id("vm"), hits[1].id.element_id("vm"));
            s.overlay.palette_mut().unwrap().query = "lab".into();
            s.refresh_palette();
            let hits = &s.overlay.palette().unwrap().rows;
            assert_eq!(hits.len(), 1);
            assert!(matches!(&hits[0].id,Resource::Incus{remote,..} if remote==&second));
            s.close_palette(w, cx);
            s.filter = "lab".into();
            s.rebuild_sidebar();
            assert_eq!(s.nav.rows.len(), 1);
            assert!(
                matches!(&s.nav.rows[0].choice.id, Resource::Incus {remote,..} if remote == &second)
            );
            assert!(s.nav.rows[0].hint.is_none());
            s.reload_inventory(cx);
            assert!(s.nav.rows.is_empty());
            assert!(!s.select_vm_source(&second, &id("demo"), w, cx));
        })
    });
}

#[test]
fn diagnostics_bound_history_and_never_include_credentials() {
    let mut log = diagnostics::History::default();
    let profile = rdp::Profile::new(None, "internal", "private-login", "secret-name", "").unwrap();
    let desktop = Resource::Rdp(Arc::new(profile));
    for serial in 1..=70 {
        log.log(serial, &desktop, "已连接");
    }
    assert_eq!(log.recent().count(), 64);
    assert_eq!(log.recent().next().unwrap().serial, 70);
    assert_eq!(log.recent().last().unwrap().serial, 7);
    assert!(
        log.recent()
            .all(|e| e.protocol == "RDP" && e.text == "已连接")
    );
}

#[gpui::test]
fn palette_keeps_the_same_target_or_requires_reselection(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            let mut original = s.incus.vms[0].clone();
            original.state = incus::Status::Running;
            s.set_vms(vec![original.clone()]);
            s.open_palette(w, cx);
            let other = Vm {
                id: id("alpha"),
                ..original.clone()
            };
            s.set_vms(vec![other.clone(), original]);
            assert!(s.overlay.palette().unwrap().selected.as_ref() == Some(&resource("demo")));
            s.set_vms(vec![other]);
            s.handle_palette_key(&gpui::Keystroke::parse("enter").unwrap(), w, cx);
            assert!(
                s.overlay.palette().is_some(),
                "the other machine was never selected"
            );
            s.handle_palette_key(&gpui::Keystroke::parse("down").unwrap(), w, cx);
            assert!(s.overlay.palette().unwrap().selected.as_ref() == Some(&resource("alpha")));
        })
    });
}

#[gpui::test]
fn refreshed_remote_address_detaches_old_tabs_and_invalidates_inflight_lists(
    cx: &mut TestAppContext,
) {
    let (view, cx) = cx.add_window_view(manager);
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            s.incus.remote = Ok(Arc::new(Remote::Local("original".into())));
            let original = resource("demo");
            s.attach_console(1, original.clone(), session::ConsoleHandle::channel().0);
            let epoch = s.incus.remote_epoch;
            let mut entries = s.incus.remotes.clone();
            entries[0].default = false;
            s.replace_remotes(entries.clone(), w, cx);
            assert!(s.is_open(&original));
            assert_eq!(s.incus.remote_epoch, epoch);
            entries[0].address = "unix://relative-not-usable".into();
            s.replace_remotes(entries, w, cx);
            assert!(!s.is_open(&original));
            assert_eq!(s.active_tab().unwrap().serial, 1);
            assert!(s.incus.remote.is_err());
            assert!(s.incus.vms.is_empty());
            assert!(!s.apply_list(epoch, Ok(vec![])));
        })
    });
}

#[gpui::test]
fn switching_tabs_does_not_emit_duplicate_audio_events(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    cx.update(|_, app| {
        view.update(app, |s, _| {
            let frame = desktop_frame(32);
            for (serial, name) in [(1, "one"), (2, "two")] {
                s.attach_console(serial, resource(name), session::ConsoleHandle::channel().0);
                s.tabs
                    .iter_mut()
                    .find(|t| t.serial == serial)
                    .unwrap()
                    .frame = Some(frame.clone());
            }
            assert!(s.record_audio_changes());
            assert_eq!(s.history.recent().count(), 2);
            s.set_active(Some(resource("two")));
            assert!(!s.record_audio_changes());
            s.tabs[0].handle.audio.reset(audio::AudioStatus::Idle);
            assert!(!s.record_audio_changes());
            assert_eq!(s.history.recent().count(), 3);
            assert_eq!(s.history.recent().next().unwrap().serial, 1);
        })
    });
}

#[gpui::test]
fn vnc_profiles_are_searchable_without_incus_and_never_save_the_password(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vnc.json");
    let (view, cx) = cx.add_window_view(manager);
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.vnc = vnc::VncProvider::open(Some(path.clone()));
            cx.notify();
        })
    });
    cx.run_until_parked();
    click_ui(cx, "connection-add");
    let add = cx.debug_bounds("vnc-add").unwrap().center();
    cx.simulate_click(add, Default::default());
    assert!(cx.debug_bounds("vnc-connect").is_some());
    assert!(cx.debug_bounds("rdp-remember").is_none());
    cx.simulate_keystrokes("p c tab s e c r e t escape");
    assert!(!path.exists());
    click_ui(cx, "connection-add");
    cx.simulate_click(add, Default::default());
    cx.simulate_keystrokes("p c tab s e c r e t tab l a b tab d e v");
    let save = cx.debug_bounds("vnc-save").unwrap().center();
    cx.simulate_click(save, Default::default());
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("secret") && !text.contains("password") && !text.contains("username"));
    let provider = vnc::VncProvider::open(Some(path.clone()));
    assert_eq!(provider.items[0].address, "pc:5900");
    assert_eq!(provider.items[0].group, "dev");
    cx.simulate_keystrokes("cmd-p v n c");
    assert!(cx.debug_bounds("choice-lab").is_some());
    cx.simulate_keystrokes("enter");
    let remove = cx.debug_bounds("vnc-remove").unwrap().center();
    cx.simulate_click(remove, Default::default());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    let confirm = cx.debug_bounds("vnc-remove").unwrap().center();
    cx.simulate_click(confirm, Default::default());
    assert!(vnc::VncProvider::open(Some(path)).items.is_empty());
}

#[gpui::test]
fn vnc_workspace_restores_only_saved_profiles_and_retries_in_place(cx: &mut TestAppContext) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vnc.json");
    let rdp_path = dir.path().join("rdp.json");
    let profile = vnc::Profile::new(None, &address, "desk", "lab").unwrap();
    let temp = vnc::Profile::new(None, "::1", "temp", "").unwrap();
    assert_eq!(temp.address, "[::1]:5900");
    let (view, cx) = cx.add_window_view(manager);
    cx.update(|_, app| {
        view.update(app, |s, _| {
            s.rdp = rdp::RdpProvider::open(Some(rdp_path.clone()));
            s.vnc = vnc::VncProvider::open(Some(path.clone()));
            s.vnc.update(profile.clone(), false).unwrap();
            s.restore_workspace(true);
            s.attach_console(
                1,
                Resource::Vnc(Arc::new(profile)),
                session::ConsoleHandle::channel().0,
            );
            s.attach_console(
                2,
                Resource::Vnc(Arc::new(temp)),
                session::ConsoleHandle::channel().0,
            );
            s.save_workspace();
        })
    });
    let data = std::fs::read_to_string(dir.path().join("workspace.json")).unwrap();
    assert!(!data.contains(&address) && !data.contains("temp"));
    let (other, cx) = cx.add_window_view(manager);
    cx.update(|_, app| {
        other.update(app, |s, cx| {
            s.rdp = rdp::RdpProvider::open(Some(rdp_path));
            s.vnc = vnc::VncProvider::open(Some(path));
            s.restore_workspace(true);
            assert_eq!(s.tabs.len(), 1);
            assert!(s.tabs[0].restored);
            cx.notify();
        })
    });
    cx.run_until_parked();
    let retry = cx.debug_bounds("vnc-retry").unwrap().center();
    cx.simulate_click(retry, Default::default());
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("vnc-retry").is_some());
    cx.simulate_click(retry, Default::default());
    cx.simulate_keystrokes("enter");
    cx.update(|_, app| {
        other.update(app, |s, _| {
            assert_eq!(s.tabs.len(), 1);
            assert!(!s.tabs[0].restored);
            assert_eq!(s.tabs[0].serial, 2);
            assert!(!s.end_session(1));
            assert!(s.end_session(2));
            assert!(s.active_tab().unwrap().disconnected.is_some());
        })
    });
}

#[gpui::test]
fn vnc_stacked_displays_share_pointer_geometry_and_follow_layout_changes(cx: &mut TestAppContext) {
    use session::{ConsoleFrame, Screen};
    use ui::MonitorView;
    let (view, cx) = cx.add_window_view(manager);
    let (handle, mut input) = session::ConsoleHandle::channel();
    let (tx, rx) = futures::channel::mpsc::unbounded();
    let p = vnc::Profile::new(None, "example", "mac", "").unwrap();
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.attach_console(1, Resource::Vnc(Arc::new(p)), handle);
            s.watch_frames(1, rx, cx);
        })
    });
    let send = |screens| {
        let frame = image::Frame::new(image::RgbaImage::new(855, 1196));
        tx.unbounded_send(ConsoleFrame {
            image: Arc::new(RenderImage::new(smallvec::smallvec![frame])),
            screens,
        })
        .unwrap();
    };
    let pair = Some([Screen::new(0, 640, 855, 556), Screen::new(34, 0, 360, 640)]);
    send(pair);
    cx.run_until_parked();
    let area = cx.debug_bounds("screen-1").unwrap();
    cx.update(|_, app| {
        let s = view.read(app);
        assert_eq!(s.tabs[0].monitor, MonitorView::Primary);
        assert!(s.send_mouse_motion(area.center()));
    });
    assert!(matches!(
        input.try_recv(),
        Ok(InputEvent::MouseMotion {
            x: 427,
            y: 917..=918
        })
    ));
    let secondary = cx.debug_bounds("monitor-2").unwrap().center();
    cx.simulate_click(secondary, Default::default());
    send(pair);
    cx.run_until_parked();
    cx.update(|_, app| {
        let s = view.read(app);
        assert_eq!(s.tabs[0].monitor, MonitorView::Secondary);
        assert!(!s.send_mouse_motion(area.origin));
        assert!(s.send_mouse_motion(area.center()));
    });
    assert!(matches!(
        input.try_recv(),
        Ok(InputEvent::MouseMotion {
            x: 213..=214,
            y: 319..=320
        })
    ));
    let detach = cx.debug_bounds("monitor-3").unwrap().center();
    cx.simulate_click(detach, Default::default());
    cx.run_until_parked();
    let companion = cx.update(|w, app| {
        app.windows()
            .into_iter()
            .find(|id| *id != w.window_handle())
            .unwrap()
    });
    let mut second = gpui::VisualTestContext::from_window(companion, &cx.cx);
    let center =
        second.update(|w, _| Bounds::new(point(px(0.), px(0.)), w.viewport_size()).center());
    second.simulate_mouse_down(center, MouseButton::Left, Default::default());
    assert!(matches!(
        input.try_recv(),
        Ok(InputEvent::MouseMotion {
            x: 213..=214,
            y: 319..=320
        })
    ));
    assert!(matches!(
        input.try_recv(),
        Ok(InputEvent::MouseButton { pressed: true, .. })
    ));
    send(None);
    cx.run_until_parked();
    assert!(matches!(
        input.try_recv(),
        Ok(InputEvent::MouseButton { pressed: false, .. })
    ));
    cx.update(|_, app| {
        assert_eq!(app.windows().len(), 1);
        let s = view.read(app);
        assert_eq!(s.tabs[0].monitor, MonitorView::Both);
        assert!(!s.tabs[0].dual_ready());
    });
}

#[gpui::test]
fn source_tabs_share_filter_and_keep_the_active_console(cx: &mut TestAppContext) {
    use crate::navigation::Source;
    let (view, cx) = cx.add_window_view(manager);
    let p = rdp::Profile::new(
        Some(uuid::Uuid::nil()),
        "demo.local",
        "user",
        "demo",
        "team",
    )
    .unwrap();
    let (handle, mut input) = session::ConsoleHandle::channel();
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.rdp.items.push(p.clone());
            s.vnc
                .items
                .push(vnc::Profile::new(Some(p.id), "demo.local", "demo", "team").unwrap());
            s.nav
                .activity
                .favorites
                .insert(navigation::Key::Vnc { vnc: p.id });
            s.set_vms(vec![
                s.incus.vms[0].clone(),
                Vm {
                    id: id("other"),
                    state: incus::Status::Running,
                    location: "".into(),
                },
            ]);
            s.attach_console(32, resource("demo"), handle);
            let vm = s.nav_key(&resource("demo")).unwrap();
            s.nav.activity.favorites.insert(vm);
            s.nav.activity.favorites.insert(navigation::Key::Rdp(p.id));
            cx.notify();
        })
    });
    cx.run_until_parked();
    const VM: &str = "vm-incus-4:mock-4:testdemo";
    const RDP: &str = "vm-rdp-00000000-0000-0000-0000-000000000000";
    const VNC: &str = "vm-vnc-00000000-0000-0000-0000-000000000000";
    for target in [
        VM,
        RDP,
        VNC,
        "source-all",
        "source-incus",
        "source-rdp",
        "source-vnc",
    ] {
        assert!(cx.debug_bounds(target).is_some(), "{target}");
    }
    cx.simulate_keystrokes("cmd-f d e m");
    cx.update(|_, app| {
        let s = view.read(app);
        assert_eq!(s.filter, "dem");
        assert_eq!(s.nav.rows.len(), 3);
        let labels: std::collections::BTreeSet<_> = s
            .nav
            .rows
            .iter()
            .filter_map(|row| row.hint.as_ref().map(SharedString::as_ref))
            .collect();
        assert_eq!(
            labels,
            std::collections::BTreeSet::from(["Incus", "RDP", "VNC"])
        );
    });
    let mut positions = [VM, RDP, VNC].map(|target| cx.debug_bounds(target).unwrap().center().y);
    positions.sort();
    assert_eq!(positions[1] - positions[0], px(34.));
    assert_eq!(positions[2] - positions[1], px(34.));
    for (tab, source) in [
        ("source-incus", Source::Incus),
        ("source-rdp", Source::Rdp),
        ("source-vnc", Source::Vnc),
        ("source-all", Source::All),
    ] {
        let pos = cx.debug_bounds(tab).unwrap().center();
        cx.simulate_click(pos, Default::default());
        cx.run_until_parked();
        cx.update(|_, app| {
            let s = view.read(app);
            assert!(s.nav.source == source);
            assert_eq!(s.nav.rows.len(), if source == Source::All { 3 } else { 1 });
            assert!(
                s.nav
                    .rows
                    .iter()
                    .all(|row| source.includes(row.key.as_ref().unwrap()))
            );
            assert_eq!(s.nav.rows[0].hint.is_some(), source == Source::All);
            assert_eq!(s.filter, "dem");
            assert_eq!(s.active_tab().unwrap().serial, 32);
            assert!(s.connecting.is_empty());
            assert!(s.incus.current_remote == "mock");
        });
    }
    let clear = cx.debug_bounds("clear-search").unwrap().center();
    cx.simulate_click(clear, Default::default());
    assert!(cx.update(|_, app| view.read(app).filter.is_empty()));
    assert!(input.try_recv().is_err());
}

#[gpui::test]
fn incus_star_and_profile_menu_never_open_a_connection(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rdp.json");
    let p = rdp::Profile::new(Some(uuid::Uuid::nil()), "test", "a", "demo", "").unwrap();
    let (view, cx) = cx.add_window_view(manager);
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.rdp = rdp::RdpProvider::open(Some(path.clone()));
            s.rdp.update(p.clone(), false).unwrap();
            s.incus.vms[0].state = incus::Status::Running;
            s.rebuild_sidebar();
            cx.notify();
        })
    });
    cx.run_until_parked();
    let star = cx
        .debug_bounds("favorite-incus-4:mock-4:testdemo")
        .unwrap()
        .center();
    cx.simulate_click(star, Default::default());
    cx.run_until_parked();
    let pos = cx
        .debug_bounds("vm-rdp-00000000-0000-0000-0000-000000000000")
        .unwrap()
        .center();
    cx.simulate_mouse_down(pos, MouseButton::Right, Default::default());
    cx.simulate_mouse_up(pos, MouseButton::Right, Default::default());
    let menu = cx.debug_bounds("menu-favorite").unwrap().center();
    cx.simulate_click(menu, Default::default());
    cx.run_until_parked();
    cx.update(|_, app| {
        let s = view.read(app);
        assert!(s.tabs.is_empty() && s.connecting.is_empty());
        assert!(matches!(s.overlay, Overlay::None));
        assert_eq!(s.nav.activity.favorites.len(), 2);
        assert!(s.nav.activity.recent.is_empty());
        assert_eq!(
            navigation::Activity::load(&path, &s.rdp.items)
                .unwrap()
                .favorites,
            s.nav.activity.favorites
        );
    });
    let more = cx
        .debug_bounds("more-rdp-00000000-0000-0000-0000-000000000000")
        .unwrap()
        .center();
    cx.simulate_click(more, Default::default());
    assert!(cx.debug_bounds("menu-edit").is_some());
    assert!(cx.debug_bounds("rdp-connect").is_none());
    cx.simulate_keystrokes("escape");
    assert!(cx.update(|_, app| matches!(view.read(app).overlay, Overlay::None)));
}

#[gpui::test]
fn incus_recent_waits_for_first_frame_and_scopes_clear(cx: &mut TestAppContext) {
    use crate::navigation::{Activity, Change, Key};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rdp.json");
    let (view, cx) = cx.add_window_view(manager);
    let p = rdp::Profile::new(None, "test", "a", "demo", "").unwrap();
    let (tx, rx) = futures::channel::mpsc::unbounded();
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.rdp = rdp::RdpProvider::open(Some(path.clone()));
            s.rdp.update(p.clone(), false).unwrap();
            s.attach_console(4, resource("demo"), session::ConsoleHandle::channel().0);
            s.watch_frames(4, rx, cx);
            cx.notify();
        })
    });
    cx.run_until_parked();
    assert!(!dir.path().join("navigation.json").exists());
    tx.unbounded_send(desktop_frame(16)).unwrap();
    cx.run_until_parked();
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            assert_eq!(
                s.nav.activity.recent,
                vec![s.nav_key(&resource("demo")).unwrap()]
            );
            s.record_activity(Change::Connected(Arc::new(p.clone())), cx);
        })
    });
    cx.run_until_parked();
    tx.unbounded_send(desktop_frame(18)).unwrap();
    cx.run_until_parked();
    cx.update(|_, app| {
        let s = view.read(app);
        assert_eq!(s.nav.activity.recent.len(), 2);
        assert_eq!(s.nav.activity.recent[0], Key::Rdp(p.id));
    });
    for id in ["source-incus", "sidebar-settings", "nav-clear-recent"] {
        let point = cx.debug_bounds(id).unwrap().center();
        cx.simulate_click(point, Default::default());
    }
    cx.simulate_prompt_answer("清空");
    cx.run_until_parked();
    let store = Activity::load(&path, std::slice::from_ref(&p)).unwrap();
    assert_eq!(store.recent, vec![Key::Rdp(p.id)]);
    assert!(!store.has_history(navigation::Source::Incus));
    assert_eq!(cx.update(|_, app| view.read(app).nav.rows.len()), 1);
    assert!(cx.update(|_, app| view.read(app).active_tab().unwrap().serial == 4));
}

#[gpui::test]
fn small_window_keeps_source_tabs_and_rdp_actions_in_reach(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    cx.simulate_resize(size(px(680.), px(360.)));
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.set_vms(
                (0..40)
                    .map(|n| Vm {
                        id: id(&format!("vm-{n}")),
                        state: incus::Status::Running,
                        location: "".into(),
                    })
                    .collect(),
            );
            s.push_message("server unavailable".into(), Severity::ListError);
            cx.notify();
        })
    });
    cx.run_until_parked();
    let source = cx.debug_bounds("source-rdp").unwrap().center();
    assert!(source.y < px(100.));
    cx.simulate_click(source, Default::default());
    click_ui(cx, "connection-add");
    let add = cx.debug_bounds("rdp-add").unwrap().center();
    assert!(add.y > source.y && add.y < px(300.));
    cx.simulate_click(add, Default::default());
    assert!(cx.update(|_, app| matches!(view.read(app).overlay, Overlay::Direct(_))));
    cx.simulate_keystrokes("escape");
    let pos = cx.debug_bounds("source-incus").unwrap().center();
    cx.simulate_click(pos, Default::default());
    let menu = cx.debug_bounds("sidebar-settings").unwrap().center();
    cx.simulate_click(menu, Default::default());
    let manage = cx.debug_bounds("manage-remotes").unwrap().center();
    assert!(manage.y > px(0.) && manage.y < menu.y);
}

#[gpui::test]
fn vnc_sidebar_actions_and_history_are_isolated_from_an_identical_rdp_id(cx: &mut TestAppContext) {
    use navigation::{Key, Source};
    let dir = tempfile::tempdir().unwrap();
    let uid = uuid::Uuid::nil();
    let v = vnc::Profile::new(Some(uid), "office", "desk", "team").unwrap();
    let r = rdp::Profile::new(Some(uid), "office", "demo", "desk", "team").unwrap();
    let (view, cx) = cx.add_window_view(manager);
    let (tx, rx) = futures::channel::mpsc::unbounded();
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.rdp = rdp::RdpProvider::open(Some(dir.path().join("rdp.json")));
            s.vnc = vnc::VncProvider::open(Some(dir.path().join("vnc.json")));
            s.rdp.update(r.clone(), false).unwrap();
            s.vnc.update(v.clone(), false).unwrap();
            s.record_activity(navigation::Change::Connected(Arc::new(r.clone())), cx);
            cx.notify();
        })
    });
    cx.run_until_parked();
    let source = cx.debug_bounds("source-vnc").unwrap().center();
    cx.simulate_click(source, Default::default());
    cx.simulate_keystrokes("cmd-n");
    assert!(cx.debug_bounds("vnc-connect").is_some());
    cx.simulate_keystrokes("escape");
    let more = cx
        .debug_bounds("more-vnc-00000000-0000-0000-0000-000000000000")
        .unwrap()
        .center();
    cx.simulate_click(more, Default::default());
    let edit = cx.debug_bounds("menu-edit").unwrap().center();
    cx.simulate_click(edit, Default::default());
    assert!(cx.debug_bounds("vnc-remove").is_some());
    cx.simulate_keystrokes("escape");
    let star = cx
        .debug_bounds("favorite-vnc-00000000-0000-0000-0000-000000000000")
        .unwrap()
        .center();
    cx.simulate_click(star, Default::default());
    cx.run_until_parked();
    let key = Key::Vnc { vnc: uid };
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            assert!(s.tabs.is_empty() && matches!(s.overlay, Overlay::None));
            assert!(s.nav.activity.favorites.contains(&key));
            assert!(!s.nav.activity.favorites.contains(&Key::Rdp(uid)));
            s.open_palette(w, cx);
            assert!(
                matches!(&s.overlay.palette().unwrap().rows[0].id,Resource::Vnc(p) if p.id==uid)
            );
            s.dismiss_overlay(w);
            s.attach_console(
                77,
                Resource::Vnc(Arc::new(v.clone())),
                session::ConsoleHandle::channel().0,
            );
            s.watch_frames(77, rx, cx);
            assert_eq!(s.nav.activity.recent, vec![Key::Rdp(uid)]);
            cx.notify();
        })
    });
    tx.unbounded_send(desktop_frame(48)).unwrap();
    cx.run_until_parked();
    cx.update(|_, app| {
        let s = view.read(app);
        assert!(s.nav.source == Source::Vnc);
        assert_eq!(s.nav.activity.recent, vec![key.clone(), Key::Rdp(uid)]);
        assert_eq!(s.nav.rows.len(), 1);
    });
    click_ui(cx, "sidebar-settings");
    let clear = cx.debug_bounds("nav-clear-recent").unwrap().center();
    cx.simulate_click(clear, Default::default());
    cx.simulate_prompt_answer("清空");
    cx.run_until_parked();
    tx.unbounded_send(desktop_frame(64)).unwrap();
    cx.run_until_parked();
    cx.update(|_, app| {
        let s = view.read(app);
        assert_eq!(s.nav.activity.recent, vec![Key::Rdp(uid)]);
        assert!(s.nav.activity.favorites.contains(&key));
        assert_eq!(s.active_tab().unwrap().serial, 77);
    });
}

#[gpui::test]
fn temporary_and_retargeted_vnc_frames_do_not_enter_recent(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vnc.json");
    let (view, cx) = cx.add_window_view(manager);
    let saved = vnc::Profile::new(None, "pc", "old", "").unwrap();
    let temp = vnc::Profile::new(None, "pc", "temporary", "").unwrap();
    let replaced = vnc::Profile::new(Some(saved.id), "new-host", "old", "").unwrap();
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.vnc = vnc::VncProvider::open(Some(path.clone()));
            s.vnc.update(saved.clone(), false).unwrap();
            s.record_console_frame(Resource::Vnc(Arc::new(temp)), cx);
            s.record_console_frame(Resource::Vnc(Arc::new(saved.clone())), cx);
            // The app still has the old row while another client edits the file.
            let mut other = vnc::VncProvider::open(Some(path.clone()));
            other.update(replaced.clone(), false).unwrap();
        })
    });
    cx.run_until_parked();
    assert!(cx.update(|_, app| view.read(app).nav.activity.recent.is_empty()));
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.vnc = vnc::VncProvider::open(Some(path.clone()));
            s.record_console_frame(Resource::Vnc(Arc::new(replaced)), cx);
        })
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view.read(app).nav.activity.recent.clone()),
        vec![navigation::Key::Vnc { vnc: saved.id }]
    );
    let stored = std::fs::read_to_string(dir.path().join("navigation.json")).unwrap();
    assert!(!stored.contains("new-host"));
}

#[gpui::test]
fn sidebar_keeps_order_until_explicit_refresh_while_palette_ranks_live(cx: &mut TestAppContext) {
    use navigation::{Activity, Change, Key};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rdp.json");
    let rdp = rdp::Profile::new(None, "office", "user", "Alpha", "").unwrap();
    let vnc = vnc::Profile::new(None, "home", "Zulu", "").unwrap();
    let (view, cx) = cx.add_window_view(manager);
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.rdp = rdp::RdpProvider::open(Some(path.clone()));
            s.vnc = vnc::VncProvider::open(Some(dir.path().join("vnc.json")));
            s.rdp.update(rdp.clone(), false).unwrap();
            s.vnc.update(vnc.clone(), false).unwrap();
            s.rank_sidebar();
            s.record_activity(Change::VncConnected(Arc::new(vnc.clone())), cx);
            s.record_activity(Change::VncConnected(Arc::new(vnc.clone())), cx);
            s.record_activity(Change::Connected(Arc::new(rdp.clone())), cx);
        })
    });
    cx.run_until_parked();
    let names = |s: &Workspace| {
        s.nav
            .rows
            .iter()
            .map(|row| row.choice.id.name().to_string())
            .collect::<Vec<_>>()
    };
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            assert_eq!(names(s), ["Alpha", "demo", "Zulu"]);
            let mut vms = s.incus.vms.clone();
            vms[0].state = incus::Status::Running;
            s.set_vms(vms);
            assert_eq!(names(s), ["Alpha", "demo", "Zulu"]);
            s.open_palette(w, cx);
            assert!(matches!(&s.overlay.palette().unwrap().rows[0].id, Resource::Vnc(p) if p.id == vnc.id));
            s.dismiss_overlay(w);
            cx.notify();
        })
    });
    cx.run_until_parked();
    click_ui(cx, "refresh");
    cx.run_until_parked();
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            assert_eq!(names(s), ["Zulu", "Alpha", "demo"]);
            s.nav.activity = Activity::load(&path, &s.rdp.items).unwrap();
            s.rank_sidebar();
            assert_eq!(names(s), ["Zulu", "Alpha", "demo"]);
            s.record_activity(Change::Favorite(Key::Rdp(rdp.id), true), cx);
        })
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| names(view.read(app))),
        ["Alpha", "Zulu", "demo"]
    );
}

#[test]
fn repeated_titles_distinguish_projects_and_accounts_even_with_the_same_host() {
    let mut office = id("test");
    office.project = "office".into();
    let rdp = |username| {
        Resource::Rdp(Arc::new(
            rdp::Profile::new(None, "server", username, "test", "").unwrap(),
        ))
    };
    let rows = [
        resource("test"),
        Resource::Incus {
            remote: "mock".into(),
            vm: office,
        },
        rdp("alice"),
        rdp("bob"),
        resource("solo"),
    ];
    let hints = Resource::name_hints(rows.iter());
    assert_eq!(hints[0].as_ref().unwrap(), "test");
    assert_eq!(hints[1].as_ref().unwrap(), "office");
    assert!(hints[2].as_ref().unwrap().contains("alice"));
    assert!(hints[3].as_ref().unwrap().contains("bob"));
    assert!(hints[4].is_none());
}

#[gpui::test]
fn caret_tracks_focus_and_stays_inside_long_inputs(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    cx.update(|w, _| w.activate_window());
    cx.run_until_parked();
    let caret = |cx: &mut gpui::VisualTestContext, field| {
        let pos = cx
            .debug_bounds("input-caret")
            .expect("focused field needs a caret")
            .center();
        let bounds = cx.debug_bounds(field).unwrap();
        assert!(bounds.contains(&pos), "{field} {bounds:?} {pos:?}");
        pos
    };
    click_ui(cx, "filter");
    let start = caret(cx, "filter");
    cx.simulate_keystrokes("a b c");
    let end = caret(cx, "filter");
    assert!(end.x > start.x);
    cx.simulate_keystrokes("cmd-p");
    let palette = cx.debug_bounds("input-caret").unwrap().center();
    assert!(palette.x > end.x);
    cx.simulate_keystrokes("escape cmd-n");
    let first = caret(cx, "direct-Address");
    cx.update(|_, app| {
        app.write_to_clipboard(gpui::ClipboardItem::new_string("long".repeat(1000)))
    });
    cx.simulate_keystrokes("cmd-v");
    let last = caret(cx, "direct-Address");
    assert!(last.x > first.x + px(100.));
    cx.simulate_keystrokes("tab tab");
    let secret = caret(cx, "direct-Password");
    cx.simulate_keystrokes("a b c");
    assert!(caret(cx, "direct-Password").x > secret.x);
    cx.simulate_keystrokes("shift-tab");
    caret(cx, "direct-Username");
    cx.simulate_keystrokes("escape");
    click_ui(cx, "source-vnc");
    cx.simulate_keystrokes("cmd-n tab");
    caret(cx, "direct-Password");
    cx.simulate_keystrokes("escape");
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            s.overlay = Overlay::Remotes(Box::default());
            w.focus(&s.remote_focus);
            cx.notify();
        })
    });
    cx.run_until_parked();
    click_ui(cx, "add-remote");
    caret(cx, "remote-name");
    cx.simulate_keystrokes("tab");
    caret(cx, "remote-value");
    cx.simulate_keystrokes("escape escape");
    cx.update(|w, app| view.update(app, |s, cx| s.begin_rename(id("demo"), w, cx)));
    cx.run_until_parked();
    let rename = cx.debug_bounds("input-caret").unwrap().center();
    cx.simulate_keystrokes("backspace");
    assert!(cx.debug_bounds("input-caret").unwrap().center().x < rename.x);
}

#[gpui::test]
fn hiding_a_focused_search_restores_keyboard_shortcuts(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    for shortcut in [true, false] {
        cx.simulate_keystrokes("cmd-f d");
        if shortcut {
            cx.simulate_keystrokes("cmd-b");
        } else {
            click_ui(cx, "toggle-sidebar");
        }
        cx.update(|w, app| {
            let s = view.read(app);
            assert!(!s.sidebar_visible);
            assert!(s.console_focus.is_focused(w));
        });
        cx.simulate_keystrokes("cmd-b");
        assert!(cx.update(|_, app| view.read(app).sidebar_visible));
    }
}

#[gpui::test]
fn caret_blinks_only_while_an_input_has_focus(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    cx.update(|w, _| w.activate_window());
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-f");
    let tick = |cx: &mut gpui::VisualTestContext| {
        let before = cx.update(|_, app| view.read(app).render_seq);
        cx.executor().advance_clock(Duration::from_millis(600));
        cx.run_until_parked();
        cx.update(|_, app| view.read(app).render_seq) > before
    };
    assert!(tick(cx));
    cx.simulate_keystrokes("escape");
    assert!(!tick(cx));
}

#[gpui::test]
fn removed_event_source_falls_back_to_default_without_retargeting_tabs(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            s.attach_console(1, resource("demo"), session::ConsoleHandle::channel().0);
            let epoch = s.incus.remote_epoch;
            s.replace_remotes(
                vec![incus_remote::Entry {
                    name: "inm-missing-test-default".into(),
                    address: "unix://invalid".into(),
                    default: true,
                }],
                w,
                cx,
            );
            assert_eq!(s.incus.current_remote, "inm-missing-test-default");
            assert!(!s.apply_list(epoch, Ok(vec![])));
            assert!(!s.is_open(&resource("demo")));
            assert!(!s.is_open(&s.incus_resource(&id("demo"))));
            assert_eq!(s.active_tab().unwrap().serial, 1);
            s.incus.remote = Err("cached".into());
            s.refresh_connections(w, cx);
            assert!(s.incus.remote.as_ref().is_err_and(|e| e != "cached"));
        })
    });
}

#[test]
fn same_names_across_repeated_projects_use_both_remote_and_project() {
    let mut rows = Vec::new();
    for remote in ["home", "work"] {
        for project in ["alpha", "beta"] {
            rows.push(Resource::Incus {
                remote: remote.into(),
                vm: VmId {
                    project: project.into(),
                    name: "desktop".into(),
                },
            });
        }
    }
    let labels = Resource::name_hints(rows.iter());
    assert_eq!(labels[0].as_ref().unwrap(), "home/alpha");
    assert_eq!(labels[3].as_ref().unwrap(), "work/beta");
}

#[gpui::test]
fn pinyin_search_respects_sidebar_filters_and_global_palette_identity(cx: &mut TestAppContext) {
    use navigation::Source;
    let (view, cx) = cx.add_window_view(manager);
    let rdp = rdp::Profile::new(None, "win-host", "张三", "北京", "办公").unwrap();
    let vnc = vnc::Profile::new(None, "mac-host", "北京-Mac", "研发").unwrap();
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.rdp.items.push(rdp.clone());
            s.vnc.items.push(vnc.clone());
            let mut vm = s.incus.vms[0].clone();
            vm.id.project = "北京".into();
            vm.location = "上海".into();
            s.set_vms(vec![vm]);
            cx.notify();
        })
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-f b j");
    assert_eq!(cx.update(|_, app| view.read(app).nav.rows.len()), 3);
    click_ui(cx, "source-vnc");
    cx.update(|_, app| {
        let s = view.read(app);
        assert_eq!(s.nav.rows.len(), 1);
        assert!(matches!(&s.nav.rows[0].choice.id, Resource::Vnc(p) if p.id == vnc.id));
    });
    cx.simulate_keystrokes("cmd-p b e i j i n g");
    cx.update(|_, app| {
        let s = view.read(app);
        let palette = s.overlay.palette().unwrap();
        assert_eq!(palette.rows.len(), 3);
        assert!(matches!(&palette.selected, Some(Resource::Rdp(p)) if p.id == rdp.id));
        assert!(s.nav.source == Source::Vnc);
        assert_eq!(s.filter, "bj");
    });
    cx.simulate_keystrokes("escape");
    cx.update(|_, app| {
        view.update(app, |s, _| {
            s.nav.source = Source::All;
            for (term, kind) in [
                ("shanghai", Source::Incus),
                ("zhangsan", Source::Rdp),
                ("yanfa", Source::Vnc),
            ] {
                s.filter = term.into();
                s.rebuild_sidebar();
                assert_eq!(s.nav.rows.len(), 1, "{term}");
                assert!(kind.includes(s.nav.rows[0].key.as_ref().unwrap()));
            }
        })
    });
}
