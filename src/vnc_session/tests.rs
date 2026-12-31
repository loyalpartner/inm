use super::*;
use futures::StreamExt;
use tokio::net::{TcpListener, TcpStream};

async fn read<const N: usize>(stream: &mut TcpStream) -> [u8; N] {
    let mut bytes = [0; N];
    timeout(Duration::from_secs(3), stream.read_exact(&mut bytes))
        .await
        .unwrap()
        .unwrap();
    bytes
}

async fn peer(
    version: &[u8; 12],
    password: &str,
) -> (
    TcpStream,
    ConsoleHandle,
    mpsc::UnboundedReceiver<ConsoleFrame>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (handle, frames) = connect(
        listener.local_addr().unwrap().to_string(),
        Zeroizing::new(password.into()),
    );
    let (mut socket, _) = timeout(Duration::from_secs(3), listener.accept())
        .await
        .unwrap()
        .unwrap();
    socket.write_all(version).await.unwrap();
    let expected = if version == b"RFB 003.889\n" {
        b"RFB 003.008\n"
    } else {
        version
    };
    assert_eq!(read::<12>(&mut socket).await, *expected);
    (socket, handle, frames)
}

#[tokio::test]
async fn multiple_addresses_reuse_the_winning_socket_for_rfb() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let down = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!(
        "{},{}",
        down.local_addr().unwrap(),
        listener.local_addr().unwrap()
    );
    drop(down);
    let (handle, _frames) = connect(address, Zeroizing::new(String::new()));
    let (mut socket, _) = timeout(Duration::from_secs(3), listener.accept())
        .await
        .unwrap()
        .unwrap();
    socket.write_all(b"RFB 003.008\n").await.unwrap();
    assert_eq!(read::<12>(&mut socket).await, *b"RFB 003.008\n");
    handle.stop();
}

async fn init(s: &mut TcpStream) {
    assert_eq!(read::<1>(s).await, [1]);
    s.write_all(&[0, 2, 0, 1]).await.unwrap();
    s.write_all(&[0; 20]).await.unwrap();
    let commands = read::<50>(s).await;
    assert_eq!(&commands[..8], &[0, 0, 0, 0, 32, 24, 0, 1]);
    assert_eq!(&commands[20..24], &[2, 0, 0, 4]);
    assert_eq!(&commands[36..40], &(-308_i32).to_be_bytes());
    assert_eq!(&commands[40..], &[3, 0, 0, 0, 0, 0, 0, 2, 0, 1]);
}

#[tokio::test]
async fn password_session_streams_frames_and_forwards_input_while_reading_a_fragment() {
    let (mut socket, handle, mut frames) = peer(b"RFB 003.008\n", "password").await;
    socket.write_all(&[2, 1, 2]).await.unwrap();
    assert_eq!(read::<1>(&mut socket).await, [2]);
    socket
        .write_all(&std::array::from_fn::<_, 16, _>(|i| i as u8))
        .await
        .unwrap();
    // Independent test vector for the VNC bit order, both DES blocks.
    assert_eq!(
        read::<16>(&mut socket).await,
        [
            0xb8, 0x66, 0x92, 0x41, 0x25, 0xc8, 0xee, 0xbb, 0x9d, 0xeb, 0xc1, 0xdb, 0x61, 0xc5,
            0x38, 0xe2
        ]
    );
    socket.write_u32(0).await.unwrap();
    init(&mut socket).await;
    socket
        .write_all(&[
            0, 0, 0, 1, 0, 0, 0, 0, 0, 2, 0, 1, 0, 0, 0, 0, 1, 2, 3, 0, 4, 5, 6, 0,
        ])
        .await
        .unwrap();
    assert_eq!(
        read::<10>(&mut socket).await,
        [3, 1, 0, 0, 0, 0, 0, 2, 0, 1]
    );
    let frame = timeout(Duration::from_secs(3), frames.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        frame.image.as_bytes(0).unwrap(),
        &[1, 2, 3, 255, 4, 5, 6, 255]
    );

    handle.set_visible(false);
    socket
        .write_all(&[
            2, 3, 0, 0, 0, 0, 0, 0, 1, b'x', 0, 0, 0, 1, 0, 1, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0, 7,
        ])
        .await
        .unwrap();
    handle.send_input(InputEvent::MouseMotion { x: 1, y: 0 });
    handle.send_input(InputEvent::MouseButton {
        button: 1,
        pressed: true,
    });
    handle.send_input(InputEvent::MouseScroll { button: 4 });
    handle.send_input(InputEvent::KeyPress(0x1e));
    assert_eq!(
        read::<24>(&mut socket).await,
        [
            5, 0, 0, 1, 0, 0, 5, 1, 0, 1, 0, 0, 5, 9, 0, 1, 0, 0, 5, 1, 0, 1, 0, 0
        ]
    );
    assert_eq!(read::<8>(&mut socket).await, [4, 1, 0, 0, 0, 0, 0, b'a']);
    socket.write_all(&[8, 9, 0]).await.unwrap();
    assert_eq!(read::<10>(&mut socket).await[1], 1);
    assert!(frames.try_recv().is_err());
    socket.write_all(&[0, 0, 0, 0]).await.unwrap();
    assert_eq!(read::<10>(&mut socket).await[1], 1);
    handle.set_visible(true);
    let frame = timeout(Duration::from_secs(3), frames.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        frame.image.as_bytes(0).unwrap(),
        &[1, 2, 3, 255, 7, 8, 9, 255]
    );
    handle.stop();
    assert!(
        timeout(Duration::from_secs(3), frames.next())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn older_versions_skip_security_result_for_none() {
    for version in [b"RFB 003.003\n", b"RFB 003.007\n"] {
        let (mut socket, handle, _frames) = peer(version, "").await;
        if version[10] == b'3' {
            socket.write_u32(1).await.unwrap();
        } else {
            socket.write_all(&[1, 1]).await.unwrap();
            assert_eq!(read::<1>(&mut socket).await, [1]);
        }
        init(&mut socket).await;
        handle.stop();
    }
}

#[tokio::test]
async fn no_auth_downgrade_and_cancel_pending_handshake() {
    let (mut socket, handle, mut frames) = peer(b"RFB 003.008\n", "secret").await;
    socket.write_all(&[1, 1]).await.unwrap();
    assert!(
        timeout(Duration::from_secs(3), frames.next())
            .await
            .unwrap()
            .is_none()
    );
    let error = handle.failure().unwrap();
    assert!(error.contains("未提供密码认证") && !error.contains("secret"));
    let (_socket, handle, mut frames) = peer(b"RFB 003.008\n", "").await;
    handle.stop();
    assert!(
        timeout(Duration::from_secs(3), frames.next())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn overlapping_copy_resize_and_invalid_rectangles() {
    assert!(Desktop::new(0, 1).is_err() && Desktop::new(8192, 8192).is_err());
    let mut d = Desktop::new(1, 3).unwrap();
    let raw = &[
        0, 0, 1, 0, 0, 0, 0, 0, 1, 0, 3, 0, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0,
    ];
    d.message(0, &mut &raw[..]).await.unwrap();
    let copy = &[0, 0, 1, 0, 0, 0, 1, 0, 1, 0, 2, 0, 0, 0, 1, 0, 0, 0, 0];
    d.message(0, &mut &copy[..]).await.unwrap();
    assert_eq!(
        d.snapshot().as_bytes(0).unwrap(),
        &[1, 0, 0, 255, 1, 0, 0, 255, 2, 0, 0, 255]
    );
    let resize = &[0, 0, 1, 0, 0, 0, 0, 0, 2, 0, 2, 255, 255, 255, 33];
    assert_eq!(
        d.message(0, &mut &resize[..]).await.unwrap(),
        Update::Resize
    );
    assert_eq!(d.request(false), [3, 0, 0, 0, 0, 0, 0, 2, 0, 2]);
    assert!(d.message(0, &mut &raw[..]).await.is_err());
    let outside = &[0, 0, 1, 255, 255, 0, 0, 0, 2, 0, 1, 0, 0, 0, 0];
    assert!(d.message(0, &mut &outside[..]).await.is_err());
}

#[test]
fn shifted_key_release_keeps_original_keysym() {
    let mut input = input::Input::default();
    input.encode(InputEvent::KeyPress(0x2a));
    assert_eq!(input.encode(InputEvent::KeyPress(2))[7], b'!');
    input.encode(InputEvent::KeyRelease(0x2a));
    assert_eq!(
        &input.encode(InputEvent::KeyRelease(2))[..],
        &[4, 0, 0, 0, 0, 0, 0, b'!']
    );
    assert_eq!(
        &input.encode(InputEvent::KeyPress(0xe053))[6..],
        &[255, 255]
    );
}

#[tokio::test]
async fn version_38_checks_security_result_for_none_and_reports_auth_failures() {
    let (mut socket, handle, _frames) = peer(b"RFB 003.008\n", "").await;
    socket.write_all(&[1, 1]).await.unwrap();
    assert_eq!(read::<1>(&mut socket).await, [1]);
    socket.write_u32(0).await.unwrap();
    init(&mut socket).await;
    handle.stop();

    let (mut socket, handle, mut frames) = peer(b"RFB 003.008\n", "test").await;
    socket.write_all(&[1, 2]).await.unwrap();
    assert_eq!(read::<1>(&mut socket).await, [2]);
    socket.write_all(&[0; 16]).await.unwrap();
    read::<16>(&mut socket).await;
    socket.write_u32(1).await.unwrap();
    assert!(
        timeout(Duration::from_secs(3), frames.next())
            .await
            .unwrap()
            .is_none()
    );
    assert!(handle.failure().unwrap().contains("认证失败"));
}

#[tokio::test]
async fn mac_screen_sharing_negotiates_38_and_selects_the_vnc_password() {
    let (mut socket, handle, mut frames) = peer(b"RFB 003.889\n", "fixture").await;
    socket.write_all(&[5, 30, 33, 36, 35, 2]).await.unwrap();
    assert_eq!(read::<1>(&mut socket).await, [2]);
    socket.write_all(&[0; 16]).await.unwrap();
    read::<16>(&mut socket).await;
    socket.write_u32(0).await.unwrap();
    init(&mut socket).await;
    socket
        .write_all(&[
            0, 0, 0, 1, 0, 0, 0, 0, 0, 2, 0, 1, 0, 0, 0, 0, 1, 2, 3, 0, 4, 5, 6, 0,
        ])
        .await
        .unwrap();
    let frame = timeout(Duration::from_secs(3), frames.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        frame.image.as_bytes(0).unwrap(),
        &[1, 2, 3, 255, 4, 5, 6, 255]
    );
    handle.stop();
}

#[tokio::test]
async fn mac_account_only_offers_explain_the_required_setting() {
    let (mut socket, handle, mut frames) = peer(b"RFB 003.889\n", "fixture").await;
    socket.write_all(&[4, 30, 33, 36, 35]).await.unwrap();
    assert!(
        timeout(Duration::from_secs(3), frames.next())
            .await
            .unwrap()
            .is_none()
    );
    let reason = handle.failure().unwrap();
    assert!(reason.contains("屏幕共享") && !reason.contains("fixture"));
    assert_eq!(socket.read(&mut [0; 1]).await.unwrap(), 0);
}

fn layout_message(width: u16, height: u16, screens: &[[u16; 4]]) -> Vec<u8> {
    let mut bytes = vec![0, 0, 1, 0, 0, 0, 0];
    bytes.extend(width.to_be_bytes());
    bytes.extend(height.to_be_bytes());
    bytes.extend((-308_i32).to_be_bytes());
    bytes.extend([screens.len() as u8, 0, 0, 0]);
    for (index, screen) in screens.iter().enumerate() {
        bytes.extend((index as u32).to_be_bytes());
        for field in screen {
            bytes.extend(field.to_be_bytes());
        }
        bytes.extend([0; 4]);
    }
    bytes
}

#[tokio::test]
async fn extended_layout_follows_pixels_without_a_full_request_loop() {
    use session::Screen;
    let (mut socket, handle, mut frames) = peer(b"RFB 003.008\n", "").await;
    socket.write_all(&[1, 1, 0, 0, 0, 0]).await.unwrap();
    assert_eq!(read::<1>(&mut socket).await, [1]);
    init(&mut socket).await;
    socket.write_u8(0).await.unwrap();
    socket
        .write_all(&layout_message(2, 1, &[[1, 0, 1, 1], [0, 0, 1, 1]]))
        .await
        .unwrap();
    socket
        .write_all(&[
            0, 0, 0, 1, 0, 0, 0, 0, 0, 2, 0, 1, 0, 0, 0, 0, 1, 2, 3, 0, 4, 5, 6, 0,
        ])
        .await
        .unwrap();
    assert_eq!(read::<10>(&mut socket).await[1], 1);
    let frame = timeout(Duration::from_secs(3), frames.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        frame.screens,
        Some([Screen::new(1, 0, 1, 1), Screen::new(0, 0, 1, 1)])
    );
    assert_eq!(
        frame.image.as_bytes(0).unwrap(),
        &[1, 2, 3, 255, 4, 5, 6, 255]
    );
    handle.frame_painted();
    socket.write_u8(0).await.unwrap();
    socket
        .write_all(&layout_message(2, 1, &[[0, 0, 2, 1]]))
        .await
        .unwrap();
    let single = timeout(Duration::from_secs(3), frames.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(single.screens, None);
    assert_eq!(single.image.as_bytes(0), frame.image.as_bytes(0));
    handle.stop();
}

#[tokio::test]
async fn invalid_screens_fall_back_to_the_full_frame() {
    let mut d = Desktop::new(1, 1).unwrap();
    for pair in [
        [[0, 0, 10, 10], [9, 0, 10, 10]],
        [[0, 0, 10, 10], [11, 0, 10, 10]],
        [[0, 0, 10, 10], [10, 0, 0, 10]],
    ] {
        let msg = layout_message(20, 10, &pair);
        d.message(0, &mut msg.as_slice()).await.unwrap();
        assert_eq!(d.screens(), None);
    }
}

#[test]
fn apple_composite_desk_preserves_portrait_offset_and_rejects_letterboxing() {
    use session::Screen;
    let mut pixels = image::RgbaImage::new(3420, 4784);
    assert_eq!(layout::apple_screens(&pixels), None);
    // Simulate the two vertical edges of the rotated panel and the laptop.
    let lit = image::Rgba([30, 40, 50, 255]);
    for y in 0..4784 {
        let (left, right) = if y < 2560 { (136, 1575) } else { (0, 3419) };
        pixels.put_pixel(left, y, lit);
        pixels.put_pixel(right, y, lit);
    }
    assert_eq!(
        layout::apple_screens(&pixels),
        Some([
            Screen::new(0, 2560, 3420, 2224),
            Screen::new(136, 0, 1440, 2560)
        ])
    );
    let mut desk = image::RgbaImage::from_pixel(1600, 900, lit);
    assert_eq!(layout::apple_screens(&desk), None);
    for x in 0..1600 {
        for y in (0..200).chain(700..900) {
            desk.put_pixel(x, y, image::Rgba([0, 0, 0, 255]));
        }
    }
    assert_eq!(layout::apple_screens(&desk), None);
    for x in 0..920 {
        for y in 0..900 {
            desk.put_pixel(x, y, lit);
        }
    }
    assert_eq!(
        layout::apple_screens(&desk),
        Some([Screen::new(0, 0, 920, 900), Screen::new(920, 200, 680, 500)])
    );
}

#[tokio::test]
async fn mac_raw_updates_detect_the_second_panel_after_a_partial_frame() {
    use session::Screen;
    let (mut socket, handle, mut frames) = peer(b"RFB 003.889\n", "").await;
    socket.write_all(&[1, 1, 0, 0, 0, 0]).await.unwrap();
    assert_eq!(read::<1>(&mut socket).await, [1]);
    init(&mut socket).await;
    // DesktopSize, then two separate Raw updates without any screen metadata.
    socket
        .write_all(&[0, 0, 0, 1, 0, 0, 0, 0, 2, 128, 2, 128, 255, 255, 255, 33])
        .await
        .unwrap();
    assert_eq!(
        read::<10>(&mut socket).await,
        [3, 0, 0, 0, 0, 0, 2, 128, 2, 128]
    );
    for (x, y, width) in [(40_u16, 0_u16, 256_u16), (0, 320, 640)] {
        socket.write_all(&[0, 0, 0, 1]).await.unwrap();
        for n in [x, y, width, 320] {
            socket.write_u16(n).await.unwrap();
        }
        socket.write_i32(0).await.unwrap();
        socket
            .write_all(&vec![60; 4 * usize::from(width) * 320])
            .await
            .unwrap();
        let frame = timeout(Duration::from_secs(3), frames.next())
            .await
            .unwrap()
            .unwrap();
        let screens =
            (y > 0).then_some([Screen::new(0, 320, 640, 320), Screen::new(40, 0, 256, 320)]);
        assert_eq!(frame.screens, screens);
        handle.frame_painted();
        assert_eq!(read::<10>(&mut socket).await[1], 1);
    }
    handle.stop();
}
