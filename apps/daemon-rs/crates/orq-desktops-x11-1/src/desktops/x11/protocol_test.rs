//! Port of apps/daemon/src/desktops/x11/protocol.test.ts
use super::*;
use crate::desktops::x11::damage::*;
use crate::desktops::x11::xres::*;
use crate::desktops::x11::xtest::*;

fn hex(text: &str) -> Vec<u8> {
    let digits: String = text.split_whitespace().collect();
    assert_eq!(digits.len() % 2, 0);
    rt::buffer::from_hex(&digits)
}
/// `head`, then zeros up to `length` bytes.
fn padded(head: &str, length: usize) -> Bytes {
    let mut buf = hex(head);
    assert!(buf.len() <= length);
    buf.resize(length, 0);
    buf.into()
}
fn set32(buf: &mut [u8], offset: usize, value: u32) {
    buf[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

/// A 32-byte-header reply: bytes 8…31 from `fields`, then `extra` (length in 4-byte units at 4).
fn reply_fixture(sequence: u16, byte1: u8, fields: &[u8], extra: &[u8]) -> Bytes {
    let mut buf = vec![0; 32 + extra.len()];
    buf[0] = 1;
    buf[1] = byte1;
    put16(&mut buf, 2, sequence);
    set32(&mut buf, 4, extra.len() as u32 / 4);
    buf[8..8 + fields.len()].copy_from_slice(fields);
    buf[32..].copy_from_slice(extra);
    buf.into()
}
fn rect(x: i64, y: i64, width: i64, height: i64) -> DesktopRect {
    DesktopRect { x, y, width, height }
}

// x11 request encoding

/// setup request carries the byte order, version 11.0 and padded auth
#[test]
fn setup_request_carries_byte_order_version_and_padded_auth() {
    let cookie = hex("00112233445566778899aabbccddeeff");
    assert_eq!(
        encode_setup_request(Some(&XAuthData { name: "MIT-MAGIC-COOKIE-1".into(), data: cookie })),
        hex("6c00 0b00 0000 1200 1000 0000 4d49542d4d414749432d434f4f4b49452d31 0000 00112233445566778899aabbccddeeff")
    );
    assert_eq!(encode_setup_request(None), hex("6c00 0b00 0000 0000 0000 0000"));
}

/// InternAtom pads the name and sets only-if-exists
#[test]
fn intern_atom_pads_the_name_and_sets_only_if_exists() {
    assert_eq!(encode_intern_atom("WM_NAME", false), hex("10 00 0400 0700 0000 574d5f4e414d45 00"));
    assert_eq!(encode_intern_atom("WM_NAME", true)[1], 1);
    // A name that is already a multiple of four needs no padding.
    assert_eq!(encode_intern_atom("ABCD", false), hex("10 00 0300 0400 0000 41424344"));
}

/// GetProperty
#[test]
fn get_property() {
    assert_eq!(encode_get_property(0x100, 0x27, 0, 0, 0x4000, false), hex("14 00 0600 00010000 27000000 00000000 00000000 00400000"));
}

/// ChangeWindowAttributes sets only the event mask
#[test]
fn change_window_attributes_sets_only_the_event_mask() {
    assert_eq!(encode_select_input(0x200, event_mask::PROPERTY_CHANGE | event_mask::STRUCTURE_NOTIFY), hex("02 00 0400 00020000 00080000 00004200"));
}

/// GetGeometry and QueryExtension
#[test]
fn get_geometry_and_query_extension() {
    assert_eq!(encode_get_geometry(0x1e5), hex("0e 00 0200 e5010000"));
    assert_eq!(encode_query_extension("X-Resource"), hex("62 00 0500 0a00 0000 582d5265736f75726365 0000"));
}

/// SendEvent wraps a format-32 ClientMessage
#[test]
fn send_event_wraps_a_client_message() {
    let message = encode_client_message(0x400001, 0x123, &[2, 0, 0x400002]).unwrap();
    assert_eq!(message, hex("21 20 0000 01004000 23010000 02000000 00000000 02004000 00000000 00000000"));
    assert_eq!(
        encode_send_event(false, 0x1e5, event_mask::SUBSTRUCTURE_REDIRECT | event_mask::SUBSTRUCTURE_NOTIFY, &message).unwrap(),
        [hex("19 00 0b00 e5010000 00001800"), message].concat()
    );
    assert!(encode_client_message(1, 1, &[1, 2, 3, 4, 5, 6]).is_err());
    assert!(encode_send_event(false, 1, 0, &[0; 31]).is_err());
}

/// X-Resource QueryVersion and QueryClientIds with the pid mask
#[test]
fn xres_query_version_and_client_ids() {
    assert_eq!(encode_x_res_query_version(140, None), hex("8c 00 0200 01 02 0000"));
    assert_eq!(
        encode_x_res_query_client_ids(140, &[XResClientIdSpec { client: 0x400001, mask: x_res_client_id_mask::LOCAL_CLIENT_PID }]),
        hex("8c 04 0400 01000000 01004000 02000000")
    );
}

// x11 setup response decoding

/// Setup success: vendor "Test", two pixmap formats, two screens (the first with a depth-8 visual and a depth-24 TrueColor root
/// visual), MSBFirst image byte order, keycodes 8–255.
fn setup_success_fixture() -> Vec<u8> {
    let vendor = b"Test";
    let formats = hex("01 01 20 00 00000000 18 20 20 00 00000000");
    let screen = |root: u32, width: u16, height: u16, root_visual: u32, depths: &[Vec<u8>]| {
        let mut head = vec![0; 40];
        set32(&mut head, 0, root);
        put16(&mut head, 20, width);
        put16(&mut head, 22, height);
        set32(&mut head, 32, root_visual);
        head[38] = 24;
        head[39] = depths.len() as u8;
        [head, depths.concat()].concat()
    };
    // visual id, class, bits-per-rgb, colormap entries, red/green/blue masks, padding.
    let grayscale = hex("22000000 01 08 0001 00000000 00000000 00000000 00000000");
    let true_color = hex("21000000 04 08 0001 0000ff00 00ff0000 ff000000 00000000");
    let depths = [[hex("08 00 0100 00000000"), grayscale].concat(), [hex("18 00 0100 00000000"), true_color].concat()];
    let mut fixed = vec![0; 32];
    set32(&mut fixed, 0, 12_013_000); // release
    set32(&mut fixed, 4, 0x0040_0000); // resource-id-base
    set32(&mut fixed, 8, 0x001f_ffff); // resource-id-mask
    put16(&mut fixed, 16, vendor.len() as u16);
    put16(&mut fixed, 18, 0xffff);
    fixed[20] = 2; // screens
    fixed[21] = 2; // formats
    fixed[22] = 1; // image byte order: MSBFirst
    fixed[26] = 8; // min keycode
    fixed[27] = 255; // max keycode
    let body = [fixed, vendor.to_vec(), formats, screen(0x1e5, 1024, 768, 0x21, &depths), screen(0x2e5, 640, 480, 0, &[])].concat();
    let mut head = vec![0; 8];
    head[0] = 1;
    put16(&mut head, 2, 11);
    put16(&mut head, 6, (body.len() / 4) as u16);
    [head, body].concat()
}

/// success: ids, image format, keycodes, vendor and every screen's root, size and root visual
#[test]
fn setup_success() {
    let mut buf = setup_success_fixture();
    assert_eq!(setup_response_length(&buf[..8]), buf.len());
    assert_eq!(
        decode_setup_response(&buf).unwrap(),
        SetupResponse::Success(SetupInfo {
            protocol_major: 11,
            protocol_minor: 0,
            resource_id_base: 0x400000,
            resource_id_mask: 0x1fffff,
            maximum_request_length: 0xffff,
            image_byte_order: ImageByteOrder::Msb,
            min_keycode: 8,
            max_keycode: 255,
            pixmap_formats: vec![
                PixmapFormat { depth: 1, bits_per_pixel: 1, scanline_pad: 32 },
                PixmapFormat { depth: 24, bits_per_pixel: 32, scanline_pad: 32 },
            ],
            vendor: "Test".into(),
            screens: vec![
                ScreenInfo {
                    root: 0x1e5,
                    width: 1024,
                    height: 768,
                    root_depth: 24,
                    root_visual: Some(VisualInfo { id: 0x21, class: 4, bits_per_rgb: 8, red_mask: 0xff0000, green_mask: 0xff00, blue_mask: 0xff }),
                },
                ScreenInfo { root: 0x2e5, width: 640, height: 480, root_depth: 24, root_visual: None },
            ],
        })
    );
    // LSBFirst is 0.
    buf[30] = 0;
    assert!(matches!(decode_setup_response(&buf).unwrap(), SetupResponse::Success(info) if info.image_byte_order == ImageByteOrder::Lsb));
}

/// failure carries the server's reason
#[test]
fn setup_failure_carries_the_reason() {
    let reason = b"Authorization required, but n";
    let mut full = [hex("00 1d 0b00 0000 0800"), reason.to_vec(), vec![0; 3]].concat();
    put16(&mut full, 6, ((reason.len() + 3) / 4) as u16);
    assert_eq!(setup_response_length(&full), full.len());
    assert_eq!(decode_setup_response(&full).unwrap(), SetupResponse::Failed { reason: "Authorization required, but n".into() });
}

/// authenticate
#[test]
fn setup_authenticate() {
    let full = [hex("02 0000000000 0200"), b"more\0\0\0\0".to_vec()].concat();
    assert_eq!(decode_setup_response(&full).unwrap(), SetupResponse::Authenticate { reason: "more".into() });
}

// x11 server message decoding

/// framing: events and errors are 32 bytes, replies and generic events carry a length
#[test]
fn framing() {
    assert_eq!(server_message_length(&[0; 31]), None);
    assert_eq!(server_message_length(&[0; 32]), Some(32));
    assert_eq!(server_message_length(&reply_fixture(1, 0, &[0; 24], &[0; 12])), Some(44));
    let mut generic = [0; 32];
    generic[0] = 35;
    set32(&mut generic, 4, 2);
    assert_eq!(server_message_length(&generic), Some(40));
}

/// error
#[test]
fn error_message() {
    assert_eq!(
        decode_server_message(&padded("00 03 0700 01004000 0000 14 00", 32)),
        ServerMessage::Error(XErrorInfo { code: 3, sequence: 7, bad_value: 0x400001, minor_opcode: 0, major_opcode: 20 })
    );
}

/// PropertyNotify, including one delivered by SendEvent
#[test]
fn property_notify() {
    let buf = padded("1c 00 0900 e5010000 60010000 78563412 01", 32);
    let event = PropertyNotifyEvent { sequence: 9, sent: false, window: 0x1e5, atom: 0x160, time: 0x12345678, deleted: true };
    assert_eq!(decode_server_message(&buf), ServerMessage::Event(XEvent::PropertyNotify(event)));
    let mut sent = buf.to_vec();
    sent[0] = 0x80 | 28;
    assert_eq!(decode_server_message(&sent.into()), ServerMessage::Event(XEvent::PropertyNotify(PropertyNotifyEvent { sent: true, ..event })));
}

/// ConfigureNotify with signed position
#[test]
fn configure_notify_with_signed_position() {
    let buf = padded("16 00 0a00 e5010000 e5010000 00000000 fbff 0500 2003 5802 0000 00", 32);
    assert_eq!(
        decode_server_message(&buf),
        ServerMessage::Event(XEvent::ConfigureNotify(ConfigureNotifyEvent {
            sequence: 10,
            sent: false,
            event: 0x1e5,
            window: 0x1e5,
            x: -5,
            y: 5,
            width: 800,
            height: 600
        }))
    );
}

/// DestroyNotify and unknown events
#[test]
fn destroy_notify_and_unknown_events() {
    let destroy = padded("11 00 0b00 e5010000 01004000", 32);
    assert_eq!(
        decode_server_message(&destroy),
        ServerMessage::Event(XEvent::DestroyNotify(DestroyNotifyEvent { sequence: 11, sent: false, event: 0x1e5, window: 0x400001 }))
    );
    let other = padded("0c", 32); // Expose
    assert_eq!(decode_server_message(&other), ServerMessage::Event(XEvent::Other(OtherEvent { code: 12, sequence: 0, sent: false, data: other.clone() })));
}

/// replies: InternAtom, QueryExtension, GetGeometry
#[test]
fn intern_atom_query_extension_and_geometry_replies() {
    assert_eq!(decode_intern_atom_reply(&reply_fixture(1, 0, &hex("60010000"), &[])), 0x160);
    assert_eq!(
        decode_query_extension_reply(&reply_fixture(2, 0, &hex("01 8c 5a a0"), &[])),
        QueryExtensionReply { present: true, major_opcode: 140, first_event: 90, first_error: 160 }
    );
    assert_eq!(
        decode_get_geometry_reply(&reply_fixture(3, 24, &hex("e5010000 0000 0000 0004 0003 0000"), &[])),
        GeometryReply { root: 0x1e5, x: 0, y: 0, width: 1024, height: 768 }
    );
}

/// GetProperty reply: format 8 and 32 values, missing property
#[test]
fn get_property_replies() {
    let utf8 = "héllo".as_bytes(); // 6 bytes, padded to 8
    let fields = longs(&[0x150, 0, utf8.len() as u32]); // type, bytes after, items
    let reply = decode_get_property_reply(&reply_fixture(4, 8, &fields, &[utf8, &[0; 2]].concat()));
    assert_eq!((reply.format, reply.r#type), (8, 0x150));
    assert_eq!(to_utf8(&reply.value), "héllo");

    let windows = decode_get_property_reply(&reply_fixture(5, 32, &longs(&[33, 4, 2]), &hex("01004000 01006000")));
    assert_eq!(windows.bytes_after, 4);
    assert_eq!(property_uint32s(&windows.value), [0x400001, 0x600001]);

    let missing = decode_get_property_reply(&reply_fixture(6, 0, &[0; 24], &[]));
    assert_eq!((missing.r#type, missing.value.len()), (0, 0));
}

/// property strings split on NUL
#[test]
fn property_strings_split_on_nul() {
    assert_eq!(property_strings(b"xterm\0XTerm\0", PropertyEncoding::Latin1), ["xterm", "XTerm"]);
    assert_eq!(property_strings(b"solo", PropertyEncoding::Latin1), ["solo"]);
}

// X-Resource replies

/// QueryVersion
#[test]
fn xres_query_version_reply() {
    assert_eq!(decode_x_res_query_version_reply(&reply_fixture(1, 0, &hex("0100 0200"), &[])), ExtensionVersion { major: 1, minor: 2 });
}

/// QueryClientIds: pid value
#[test]
fn xres_client_ids_pid() {
    let ids = decode_x_res_query_client_ids_reply(&reply_fixture(7, 0, &longs(&[1]), &hex("01004000 02000000 04000000 39300000"))).unwrap();
    assert_eq!(ids, [XResClientIdValue { spec: XResClientIdSpec { client: 0x400001, mask: 2 }, values: vec![12345] }]);
    assert_eq!(pid_from_client_ids(&ids), Some(12345));
}

/// QueryClientIds: no pid known, several ids, truncation
#[test]
fn xres_client_ids_unknown_several_and_truncated() {
    let none = decode_x_res_query_client_ids_reply(&reply_fixture(8, 0, &longs(&[1]), &hex("01004000 02000000 00000000"))).unwrap();
    assert_eq!(pid_from_client_ids(&none), None);

    let two = longs(&[2]);
    let extra = hex("01004000 01000000 04000000 00004000 01004000 02000000 04000000 d2040000");
    let ids = decode_x_res_query_client_ids_reply(&reply_fixture(9, 0, &two, &extra)).unwrap();
    assert_eq!(ids.len(), 2);
    assert_eq!(pid_from_client_ids(&ids), Some(1234));

    let truncated = reply_fixture(10, 0, &two, &hex("01004000 02000000 04000000 d2040000"));
    assert!(decode_x_res_query_client_ids_reply(&truncated).unwrap_err().message().contains("truncated"));
}

// automation request encoding

/// CreateWindow: an InputOnly helper with an event mask, and attributes in mask-bit order
#[test]
fn create_window() {
    let helper = CreateWindowValues { event_mask: Some(event_mask::PROPERTY_CHANGE), ..Default::default() };
    assert_eq!(
        encode_create_window(0x400001, 0x1e5, &rect(-1, -1, 1, 1), window_class::INPUT_ONLY, &helper).unwrap(),
        hex("01 00 0900 01004000 e5010000 ffff ffff 0100 0100 0000 0200 00000000 00080000 00004000")
    );
    let all = CreateWindowValues { event_mask: Some(1), override_redirect: Some(true), background_pixel: Some(0xff0000) };
    assert_eq!(
        encode_create_window(0x400002, 0x1e5, &rect(10, 20, 64, 32), window_class::INPUT_OUTPUT, &all).unwrap(),
        hex("01 00 0b00 02004000 e5010000 0a00 1400 4000 2000 0000 0100 00000000 020a0000 0000ff00 01000000 01000000")
    );
}

/// ChangeProperty counts items in the format's units and pads the data; DeleteProperty
#[test]
fn change_and_delete_property() {
    assert_eq!(
        encode_change_property(property_mode::APPEND, 0x400001, 0x150, 31, 8, b"abc").unwrap(),
        hex("12 02 0700 01004000 50010000 1f000000 08 000000 03000000 616263 00")
    );
    assert_eq!(
        encode_change_property(property_mode::REPLACE, 0x400001, 0x150, 4, 32, &hex("50010000 51010000")).unwrap(),
        hex("12 00 0800 01004000 50010000 04000000 20 000000 02000000 50010000 51010000")
    );
    assert!(encode_change_property(property_mode::REPLACE, 1, 1, 4, 32, &[0; 6]).unwrap_err().message().contains("whole number"));
    assert_eq!(encode_delete_property(0x400001, 0x150), hex("13 00 0300 01004000 50010000"));
}

/// selections: SetSelectionOwner, GetSelectionOwner, ConvertSelection and a SelectionNotify to send
#[test]
fn selections() {
    assert_eq!(encode_set_selection_owner(0x400001, 0x1a0, 0x12345678), hex("16 00 0400 01004000 a0010000 78563412"));
    assert_eq!(encode_get_selection_owner(0x1a0), hex("17 00 0200 a0010000"));
    assert_eq!(encode_convert_selection(0x400001, 0x1a0, 0x1a1, 0x1a2, 0), hex("18 00 0600 01004000 a0010000 a1010000 a2010000 00000000"));
    let notify = encode_selection_notify(0x10, 0x600001, 0x1a0, 0x1a1, 0x1a2);
    assert_eq!(notify, padded("1f 00 0000 10000000 01006000 a0010000 a1010000 a2010000", 32));
    assert_eq!(encode_send_event(false, 0x600001, 0, &notify).unwrap()[..12], hex("19 00 0b00 01006000 00000000"));
}

/// QueryPointer, TranslateCoordinates and a ZPixmap GetImage
#[test]
fn query_pointer_translate_coordinates_and_get_image() {
    assert_eq!(encode_query_pointer(0x1e5), hex("26 00 0200 e5010000"));
    assert_eq!(encode_translate_coordinates(0x400001, 0x1e5, -3, 4).unwrap(), hex("28 00 0400 01004000 e5010000 fdff 0400"));
    assert_eq!(
        encode_get_image(image_format::Z_PIXMAP, 0x1e5, &rect(0, 256, 1920, 546), None).unwrap(),
        hex("49 02 0500 e5010000 0000 0001 8007 2202 ffffffff")
    );
}

/// keyboard: GetKeyboardMapping, ChangeKeyboardMapping (count in the header), GetModifierMapping
#[test]
fn keyboard() {
    assert_eq!(encode_get_keyboard_mapping(8, 248).unwrap(), hex("65 00 0200 08 f8 0000"));
    assert_eq!(encode_change_keyboard_mapping(0xfd, 2, &[0xe9, 0xe9]).unwrap(), hex("64 01 0400 fd 02 0000 e9000000 e9000000"));
    assert_eq!(encode_change_keyboard_mapping(0xfc, 2, &[0x41, 0, 0x42, 0]).unwrap(), hex("64 02 0600 fc 02 0000 41000000 00000000 42000000 00000000"));
    assert!(encode_change_keyboard_mapping(8, 2, &[1, 2, 3]).unwrap_err().message().contains("whole keycodes"));
    assert_eq!(encode_get_modifier_mapping(), hex("77 00 0100"));
}

/// XTEST GetVersion and FakeInput key, button and absolute motion
#[test]
fn xtest_requests() {
    assert_eq!(encode_x_test_get_version(0x85, None), hex("85 00 0200 02 00 0200"));
    assert_eq!(
        encode_x_test_fake_input(0x85, &FakeInput::new(FakeEventType::KeyPress, 38)).unwrap(),
        hex("85 02 0900 02 26 0000 00000000 00000000 0000000000000000 0000 0000 00000000000000 00")
    );
    assert_eq!(encode_x_test_fake_input(0x85, &FakeInput::new(FakeEventType::ButtonRelease, 3)).unwrap()[4..6], [5, 3]);
    assert_eq!(
        encode_x_test_fake_input(0x85, &FakeInput::motion(0x1e5, 100, -2)).unwrap(),
        hex("85 02 0900 06 00 0000 00000000 e5010000 0000000000000000 6400 feff 00000000000000 00")
    );
}

/// XFIXES QueryVersion, then DAMAGE QueryVersion, Create, Subtract and Destroy
#[test]
fn xfixes_and_damage_requests() {
    assert_eq!(encode_x_fixes_query_version(0x8b, None), hex("8b 00 0300 05000000 00000000"));
    assert_eq!(encode_damage_query_version(0x90, None), hex("90 00 0300 01000000 01000000"));
    assert_eq!(encode_damage_create(0x90, 0x400002, 0x1e5, damage_report_level::RAW_RECTANGLES), hex("90 01 0400 02004000 e5010000 00 000000"));
    assert_eq!(encode_damage_subtract(0x90, 0x400002, 0, 0), hex("90 03 0400 02004000 00000000 00000000"));
    assert_eq!(encode_damage_destroy(0x90, 0x400002), hex("90 02 0200 02004000"));
}

// automation reply and event decoding

/// GetSelectionOwner, QueryPointer and TranslateCoordinates replies
#[test]
fn selection_owner_pointer_and_coordinates_replies() {
    assert_eq!(decode_get_selection_owner_reply(&reply_fixture(1, 0, &hex("01004000"), &[])), 0x400001);
    assert_eq!(
        decode_query_pointer_reply(&reply_fixture(2, 1, &hex("e5010000 01006000 2c01 c800 0a00 f6ff 0001"), &[])),
        QueryPointerReply { same_screen: true, root: 0x1e5, child: 0x600001, root_x: 300, root_y: 200, win_x: 10, win_y: -10, mask: 0x100 }
    );
    assert_eq!(
        decode_translate_coordinates_reply(&reply_fixture(3, 1, &hex("00000000 fbff 1e00"), &[])),
        TranslateCoordinatesReply { same_screen: true, child: 0, x: -5, y: 30 }
    );
}

/// GetImage reply: depth, visual and the pixel bytes as a view
#[test]
fn get_image_reply_is_a_view() {
    let pixels = hex("0000ff00 00ff0000");
    let reply = reply_fixture(4, 24, &hex("21000000"), &pixels);
    let image = decode_get_image_reply(&reply);
    assert_eq!((image.depth, image.visual), (24, 0x21));
    assert_eq!(image.data, pixels);
    assert_eq!(image.data.as_ptr(), reply[32..].as_ptr(), "no copy of a large reply");
}

/// GetKeyboardMapping and GetModifierMapping replies
#[test]
fn keyboard_and_modifier_mapping_replies() {
    let mapping = decode_get_keyboard_mapping_reply(&reply_fixture(5, 2, &[], &hex("61000000 41000000 00000000 00000000"))).unwrap();
    assert_eq!(mapping, KeyboardMapping { keysyms_per_keycode: 2, keysyms: vec![0x61, 0x41, 0, 0] });
    // Two keycodes per modifier; zeros are unused slots.
    let modifiers = decode_get_modifier_mapping_reply(&reply_fixture(6, 2, &[], &hex("323e 4200 2569 0000 4000 0000 0000 0000 8500 0000 0000 0000"))).unwrap();
    assert_eq!(modifiers, [vec![0x32, 0x3e], vec![0x42], vec![0x25, 0x69], vec![], vec![0x40], vec![], vec![], vec![]]);
}

/// XTEST, XFIXES and DAMAGE version replies
#[test]
fn extension_version_replies() {
    assert_eq!(decode_x_test_get_version_reply(&reply_fixture(7, 2, &hex("0200"), &[])), ExtensionVersion { major: 2, minor: 2 });
    assert_eq!(decode_x_fixes_query_version_reply(&reply_fixture(8, 0, &hex("05000000 00000000"), &[])), ExtensionVersion { major: 5, minor: 0 });
    assert_eq!(decode_damage_query_version_reply(&reply_fixture(9, 0, &hex("01000000 01000000"), &[])), ExtensionVersion { major: 1, minor: 1 });
}

/// KeyPress and ButtonRelease
#[test]
fn key_press_and_button_release() {
    let mut key = hex("02 26 0c00 10000000 e5010000 01006000 00000000 2c01 c800 0a00 0b00 0100 01 00");
    let event = InputEvent {
        r#type: InputEventType::KeyPress,
        sequence: 12,
        sent: false,
        detail: 38,
        time: 0x10,
        root: 0x1e5,
        event: 0x600001,
        child: 0,
        root_x: 300,
        root_y: 200,
        event_x: 10,
        event_y: 11,
        state: 1,
    };
    assert_eq!(decode_server_message(&key.clone().into()), ServerMessage::Event(XEvent::Input(event)));
    key[0] = 5;
    let released = InputEvent { r#type: InputEventType::ButtonRelease, ..event };
    assert_eq!(decode_server_message(&key.into()), ServerMessage::Event(XEvent::Input(released)));
}

/// SelectionClear, SelectionRequest, SelectionNotify and MappingNotify
#[test]
fn selection_and_mapping_events() {
    assert_eq!(
        decode_server_message(&padded("1d 00 0100 20000000 01004000 a0010000", 32)),
        ServerMessage::Event(XEvent::SelectionClear(SelectionClearEvent { sequence: 1, sent: false, time: 0x20, owner: 0x400001, selection: 0x1a0 }))
    );
    assert_eq!(
        decode_server_message(&padded("1e 00 0200 00000000 01004000 01006000 a0010000 a1010000 a2010000", 32)),
        ServerMessage::Event(XEvent::SelectionRequest(SelectionRequestEvent {
            sequence: 2,
            sent: false,
            time: 0,
            owner: 0x400001,
            requestor: 0x600001,
            selection: 0x1a0,
            target: 0x1a1,
            property: 0x1a2
        }))
    );
    // A SelectionNotify sent by another client has the SendEvent bit.
    assert_eq!(
        decode_server_message(&padded("9f 00 0300 30000000 01004000 a0010000 a1010000 00000000", 32)),
        ServerMessage::Event(XEvent::SelectionNotify(SelectionNotifyEvent {
            sequence: 3,
            sent: true,
            time: 0x30,
            requestor: 0x400001,
            selection: 0x1a0,
            target: 0x1a1,
            property: 0
        }))
    );
    assert_eq!(
        decode_server_message(&padded("22 00 0400 01 fd 01", 32)),
        ServerMessage::Event(XEvent::MappingNotify(MappingNotifyEvent { sequence: 4, sent: false, request: 1, first_keycode: 0xfd, count: 1 }))
    );
}

/// DamageNotify: level, the more flag, the damaged area and the drawable's geometry
#[test]
fn damage_notify() {
    let event = hex("5e 80 0500 e5010000 02004000 40000000 1000 2000 3000 4000 0000 0000 8007 3804");
    let ServerMessage::Event(XEvent::Other(other)) = decode_server_message(&event.into()) else { panic!("not an extension event") };
    assert_eq!(other.code, 0x5e);
    assert_eq!(
        decode_damage_notify(&other.data),
        DamageNotify {
            level: damage_report_level::RAW_RECTANGLES,
            more: true,
            drawable: 0x1e5,
            damage: 0x400002,
            timestamp: 0x40,
            area: rect(16, 32, 48, 64),
            geometry: rect(0, 0, 1920, 1080),
        }
    );
}

/// Values outside their wire field and short buffers throw Node's `RangeError`s (Rust only: implicit in the TS).
#[test]
fn node_range_errors() {
    let message = |e: Error| (e.name().to_owned(), e.code().map(str::to_owned), e.message().to_owned());
    let expect = |code: &str, text: &str| ("RangeError".to_owned(), Some(code.to_owned()), text.to_owned());
    assert_eq!(
        message(encode_translate_coordinates(1, 1, -5_000_000_000, 0).unwrap_err()),
        expect("ERR_OUT_OF_RANGE", "The value of \"value\" is out of range. It must be >= -32768 and <= 32767. Received -5_000_000_000")
    );
    assert_eq!(
        message(encode_get_keyboard_mapping(8, 256).unwrap_err()),
        expect("ERR_OUT_OF_RANGE", "The value of \"value\" is out of range. It must be >= 0 and <= 255. Received 256")
    );
    assert_eq!(
        message(decode_setup_response(&hex("01 00 0b00 0000 0000")).unwrap_err()),
        expect("ERR_OUT_OF_RANGE", "The value of \"offset\" is out of range. It must be >= 0 and <= 6. Received 24")
    );
    assert_eq!(message(decode_setup_response(&[]).unwrap_err()), expect("ERR_BUFFER_OUT_OF_BOUNDS", "Attempt to access memory outside buffer bounds"));
}
