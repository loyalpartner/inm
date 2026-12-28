use super::*;
use gpui::{MouseButton, TestAppContext, point};

fn id(name: &str) -> VmId {
    VmId {
        project: "test".into(),
        name: name.to_owned().into(),
    }
}

fn manager(window: &mut Window, cx: &mut Context<IncusManager>) -> IncusManager {
    let mut state = IncusManager::new(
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
            state.remote_epoch = 2;
            state.refreshing = true;
            state.report_error("operation failed");
            state.push_message("stale".into(), Severity::ListError);
            assert!(!state.apply_list(0, Ok(vec![])));
            assert!(!state.apply_list(1, Err("offline".into())));
            assert!(state.refreshing);
            assert_eq!(state.vms.len(), 1);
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
            s.attach_console(1, id("a"), spice_session::ConsoleHandle::recording().0);
            s.close_tab(&id("a"));
            s.wanted = Some(3);
            s.open_palette(window, cx);
            s.attach_console(3, id("a"), spice_session::ConsoleHandle::recording().0);
            s.attach_console(2, id("b"), spice_session::ConsoleHandle::recording().0);
            assert!(s.palette_focus.is_focused(window));
            assert!(!s.end_session(1));
            assert!(s.active.as_ref() == Some(&id("a")));
            assert!(s.messages.is_empty());
            assert!(s.end_session(3));
            assert!(s.active.as_ref() == Some(&id("b")));
        })
    });
}

#[gpui::test]
fn tab_change_releases_keys_and_buttons_on_original_guest(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(manager);
    let (a, arx) = spice_session::ConsoleHandle::recording();
    let (b, brx) = spice_session::ConsoleHandle::recording();
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            s.attach_console(1, id("a"), a);
            s.attach_console(2, id("b"), b);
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
            s.set_active(Some(id("b")));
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
    let (a, rx) = spice_session::ConsoleHandle::recording();
    cx.update(|window, app| {
        view.update(app, |s, cx| {
            s.attach_console(1, id("a"), a);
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
            s.overlay = Overlay::RemoteSwitcher;
            s.remote = Ok(Arc::new(Remote::Local("unused".into())));
            cx.notify();
        })
    });
    cx.run_until_parked();
    let pos = cx.debug_bounds("remote-mock").unwrap().center();
    cx.simulate_mouse_down(pos, MouseButton::Left, Default::default());
    assert!(cx.update(|_, app| matches!(view.read(app).overlay, Overlay::RemoteSwitcher)));
    cx.simulate_mouse_up(pos, MouseButton::Left, Default::default());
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
