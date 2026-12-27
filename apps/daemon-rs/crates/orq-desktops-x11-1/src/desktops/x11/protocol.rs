//! Port of apps/daemon/src/desktops/x11/protocol.ts
//!
//! Pure encoders and decoders for the small X11 core-protocol subset the window tracker and the automation engine need. Every
//! function here is byte-in / byte-out so it can be tested against fixtures; the socket, sequence numbers and reply matching
//! live in `connection`.
//!
//! The client always speaks little-endian ('l'), so every multi-byte field is LE, and the server answers in the same order.
//! Image data is the exception: its byte order is the server's own ([`SetupInfo::image_byte_order`]), whatever the client
//! speaks.
//!
//! Decoders that read only the 32-byte header every framed server message has return the value itself and expect at least 32
//! bytes; those that follow a length the server declares return a `Result` with Node's `RangeError`. Encoders return a
//! `Result` where TS throws: a wrong-sized argument, or a coordinate or count outside its wire field.

use bytes::Bytes;
use orq_api_5::api_pkg::DesktopRect;
use rt::Error;
use rt::buffer::{from_latin1, to_latin1, to_utf8};

pub const BYTE_ORDER_LSB_FIRST: u8 = 0x6c; // 'l'

pub mod opcode {
    pub const CREATE_WINDOW: u8 = 1;
    pub const CHANGE_WINDOW_ATTRIBUTES: u8 = 2;
    pub const GET_GEOMETRY: u8 = 14;
    pub const INTERN_ATOM: u8 = 16;
    pub const CHANGE_PROPERTY: u8 = 18;
    pub const DELETE_PROPERTY: u8 = 19;
    pub const GET_PROPERTY: u8 = 20;
    pub const SET_SELECTION_OWNER: u8 = 22;
    pub const GET_SELECTION_OWNER: u8 = 23;
    pub const CONVERT_SELECTION: u8 = 24;
    pub const SEND_EVENT: u8 = 25;
    pub const QUERY_POINTER: u8 = 38;
    pub const TRANSLATE_COORDINATES: u8 = 40;
    pub const GET_INPUT_FOCUS: u8 = 43;
    pub const GET_IMAGE: u8 = 73;
    pub const QUERY_EXTENSION: u8 = 98;
    pub const CHANGE_KEYBOARD_MAPPING: u8 = 100;
    pub const GET_KEYBOARD_MAPPING: u8 = 101;
    pub const GET_MODIFIER_MAPPING: u8 = 119;
}

pub mod event_code {
    pub const KEY_PRESS: u8 = 2;
    pub const KEY_RELEASE: u8 = 3;
    pub const BUTTON_PRESS: u8 = 4;
    pub const BUTTON_RELEASE: u8 = 5;
    pub const DESTROY_NOTIFY: u8 = 17;
    pub const CONFIGURE_NOTIFY: u8 = 22;
    pub const PROPERTY_NOTIFY: u8 = 28;
    pub const SELECTION_CLEAR: u8 = 29;
    pub const SELECTION_REQUEST: u8 = 30;
    pub const SELECTION_NOTIFY: u8 = 31;
    pub const CLIENT_MESSAGE: u8 = 33;
    pub const MAPPING_NOTIFY: u8 = 34;
    pub const GENERIC_EVENT: u8 = 35;
}

pub mod event_mask {
    pub const KEY_PRESS: u32 = 0x0000_0001;
    pub const KEY_RELEASE: u32 = 0x0000_0002;
    pub const BUTTON_PRESS: u32 = 0x0000_0004;
    pub const BUTTON_RELEASE: u32 = 0x0000_0008;
    pub const STRUCTURE_NOTIFY: u32 = 0x0002_0000;
    pub const SUBSTRUCTURE_NOTIFY: u32 = 0x0008_0000;
    pub const SUBSTRUCTURE_REDIRECT: u32 = 0x0010_0000;
    pub const PROPERTY_CHANGE: u32 = 0x0040_0000;
}

/// Predefined atoms (X11 protocol appendix B) the tracker uses.
pub mod predefined_atom {
    pub const ATOM: u32 = 4;
    pub const CARDINAL: u32 = 6;
    pub const STRING: u32 = 31;
    pub const WINDOW: u32 = 33;
    pub const WM_NAME: u32 = 39;
    pub const WM_CLASS: u32 = 67;
}

pub const ANY_PROPERTY_TYPE: u32 = 0;
/// `None` for windows, atoms and other resources.
pub const NONE: u32 = 0;
/// `CurrentTime` for requests that take a timestamp.
pub const CURRENT_TIME: u32 = 0;

pub mod window_class {
    pub const COPY_FROM_PARENT: u16 = 0;
    pub const INPUT_OUTPUT: u16 = 1;
    pub const INPUT_ONLY: u16 = 2;
}

pub mod property_mode {
    pub const REPLACE: u8 = 0;
    pub const PREPEND: u8 = 1;
    pub const APPEND: u8 = 2;
}

pub mod image_format {
    pub const XY_PIXMAP: u8 = 1;
    pub const Z_PIXMAP: u8 = 2;
}

/// MappingNotify `request`.
pub mod mapping_request {
    pub const MODIFIER: u8 = 0;
    pub const KEYBOARD: u8 = 1;
    pub const POINTER: u8 = 2;
}

const CW_BACK_PIXEL: u32 = 0x0002;
const CW_OVERRIDE_REDIRECT: u32 = 0x0200;
const CW_EVENT_MASK: u32 = 0x0800;

// `Buffer.readUInt…`: Node's errors past the end.

fn read<const N: usize>(buf: &[u8], offset: usize) -> rt::Result<[u8; N]> {
    if let Some(bytes) = buf.get(offset..).and_then(<[u8]>::first_chunk) {
        return Ok(*bytes);
    }
    Err(match buf.len().checked_sub(N) {
        None => Error::node("RangeError", "ERR_BUFFER_OUT_OF_BOUNDS", "Attempt to access memory outside buffer bounds"),
        Some(last) => Error::node("RangeError", "ERR_OUT_OF_RANGE", format!("The value of \"offset\" is out of range. It must be >= 0 and <= {last}. Received {offset}")),
    })
}
pub(crate) fn read8(buf: &[u8], offset: usize) -> rt::Result<u8> {
    read::<1>(buf, offset).map(u8::from_le_bytes)
}
pub(crate) fn read16(buf: &[u8], offset: usize) -> rt::Result<u16> {
    read(buf, offset).map(u16::from_le_bytes)
}
pub(crate) fn read32(buf: &[u8], offset: usize) -> rt::Result<u32> {
    read(buf, offset).map(u32::from_le_bytes)
}

// The same inside the 32-byte header every framed message has.

pub(crate) fn u8_at(buf: &[u8], offset: usize) -> u8 {
    read8(buf, offset).unwrap_or(0)
}
pub(crate) fn u16_at(buf: &[u8], offset: usize) -> u16 {
    read16(buf, offset).unwrap_or(0)
}
pub(crate) fn u32_at(buf: &[u8], offset: usize) -> u32 {
    read32(buf, offset).unwrap_or(0)
}
pub(crate) fn i16_at(buf: &[u8], offset: usize) -> i64 {
    u16_at(buf, offset).cast_signed().into()
}

/// `buf.subarray(start, end)`, clamped.
fn range(buf: &[u8], start: usize, end: usize) -> &[u8] {
    let end = end.min(buf.len());
    &buf[start.min(end)..end]
}

fn out_of_range(value: i64, min: i64, max: i64) -> Error {
    // Node groups the digits past 2^32.
    let mut received = value.unsigned_abs().to_string();
    if value.unsigned_abs() > 1 << 32 {
        for at in (1..received.len()).rev().filter(|at| (received.len() - at) % 3 == 0).collect::<Vec<_>>() {
            received.insert(at, '_');
        }
    }
    let sign = if value < 0 { "-" } else { "" };
    Error::node("RangeError", "ERR_OUT_OF_RANGE", format!("The value of \"value\" is out of range. It must be >= {min} and <= {max}. Received {sign}{received}"))
}
/// `writeInt16LE`.
pub(crate) fn int16(value: i64) -> rt::Result<[u8; 2]> {
    i16::try_from(value).map(i16::to_le_bytes).map_err(|_| out_of_range(value, i16::MIN.into(), i16::MAX.into()))
}
/// `writeUInt16LE`.
fn uint16(value: i64) -> rt::Result<[u8; 2]> {
    u16::try_from(value).map(u16::to_le_bytes).map_err(|_| out_of_range(value, 0, u16::MAX.into()))
}
/// `writeUInt8`.
fn uint8(value: i64) -> rt::Result<u8> {
    u8::try_from(value).map_err(|_| out_of_range(value, 0, u8::MAX.into()))
}

fn put16(buf: &mut [u8], offset: usize, value: u16) {
    buf[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}
/// Little-endian 32-bit values, one after another.
pub(crate) fn longs(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|value| value.to_le_bytes()).collect()
}
fn pad4(buf: &mut Vec<u8>) {
    buf.resize(buf.len().next_multiple_of(4), 0);
}

/// A request buffer: `opcode`, the header data byte, and a body padded to 4 bytes.
fn request(opcode: u8, data: u8, body: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(4 + body.len().next_multiple_of(4));
    buf.extend([opcode, data, 0, 0]);
    buf.extend_from_slice(body);
    pad4(&mut buf);
    let units = (buf.len() / 4) as u16;
    put16(&mut buf, 2, units);
    buf
}
/// A name's length, two unused bytes and its Latin-1 bytes.
fn name_body(name: &str) -> Vec<u8> {
    let bytes = from_latin1(name);
    let mut body = vec![0; 4];
    put16(&mut body, 0, bytes.len() as u16);
    body.extend(bytes);
    body
}

/// The version a QueryVersion / GetVersion reply of an extension carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtensionVersion {
    pub major: u32,
    pub minor: u32,
}

/// An extension request, its body padded to 4 bytes: `major` is the extension opcode, `minor` the header data byte.
pub fn extension_request(major: u8, minor: u8, body: &[u8]) -> Vec<u8> {
    request(major, minor, body)
}

// ---------------------------------------------------------------------------
// Connection setup
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XAuthData {
    pub name: String,
    pub data: Vec<u8>,
}

/// The connection setup request: byte order, version 11.0 and the padded authorization.
pub fn encode_setup_request(auth: Option<&XAuthData>) -> Vec<u8> {
    let name = auth.map(|auth| from_latin1(&auth.name)).unwrap_or_default();
    let data = auth.map_or(&[][..], |auth| &auth.data);
    let mut buf = vec![0; 12];
    buf[0] = BYTE_ORDER_LSB_FIRST;
    put16(&mut buf, 2, 11);
    put16(&mut buf, 4, 0);
    put16(&mut buf, 6, name.len() as u16);
    put16(&mut buf, 8, data.len() as u16);
    buf.extend_from_slice(&name);
    pad4(&mut buf);
    buf.extend_from_slice(data);
    pad4(&mut buf);
    buf
}

/// A visual's colour masks (TrueColor / DirectColor pixels hold red, green and blue at these bits).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisualInfo {
    pub id: u32,
    /// 4 TrueColor, 5 DirectColor; 0–3 are colormapped.
    pub class: u8,
    pub bits_per_rgb: u8,
    pub red_mask: u32,
    pub green_mask: u32,
    pub blue_mask: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenInfo {
    pub root: u32,
    pub width: i64,
    pub height: i64,
    pub root_depth: u8,
    /// The root window's visual, or `None` when the setup does not list it under the root depth.
    pub root_visual: Option<VisualInfo>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixmapFormat {
    pub depth: u8,
    pub bits_per_pixel: u8,
    pub scanline_pad: u8,
}

rt::string_enum! {
    /// The byte order of image data: `lsb` (LSBFirst) or `msb` (MSBFirst).
    pub enum ImageByteOrder { Lsb = "lsb", Msb = "msb" }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetupInfo {
    pub protocol_major: u16,
    pub protocol_minor: u16,
    pub resource_id_base: u32,
    pub resource_id_mask: u32,
    /// In 4-byte units.
    pub maximum_request_length: i64,
    /// The byte order of image data (GetImage replies), independent of the connection's.
    pub image_byte_order: ImageByteOrder,
    pub min_keycode: u8,
    pub max_keycode: u8,
    pub pixmap_formats: Vec<PixmapFormat>,
    pub vendor: String,
    pub screens: Vec<ScreenInfo>,
}

/// The server's answer to the setup request (TS: tagged by `status`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetupResponse {
    Success(SetupInfo),
    Failed { reason: String },
    Authenticate { reason: String },
}

/// Total byte length of the setup response, given at least its first 8 bytes.
pub fn setup_response_length(header: &[u8]) -> usize {
    8 + usize::from(u16_at(header, 6)) * 4
}

/// The setup response; fails on an unknown status or a body shorter than it declares.
pub fn decode_setup_response(buf: &[u8]) -> rt::Result<SetupResponse> {
    let status = read8(buf, 0)?;
    if status == 0 {
        let reason_length = usize::from(read8(buf, 1)?);
        return Ok(SetupResponse::Failed { reason: to_latin1(range(buf, 8, 8 + reason_length)) });
    }
    if status == 2 {
        let reason = to_latin1(range(buf, 8, buf.len()));
        return Ok(SetupResponse::Authenticate { reason: reason.trim_end_matches('\0').to_owned() });
    }
    if status != 1 {
        return Err(Error::new(format!("X11 setup: unknown status {status}")));
    }
    let vendor_length = usize::from(read16(buf, 24)?);
    let screen_count = read8(buf, 28)?;
    let format_count = read8(buf, 29)?;
    let mut offset = 40 + vendor_length.next_multiple_of(4);
    let mut pixmap_formats = Vec::new();
    for _ in 0..format_count {
        pixmap_formats.push(PixmapFormat { depth: read8(buf, offset)?, bits_per_pixel: read8(buf, offset + 1)?, scanline_pad: read8(buf, offset + 2)? });
        offset += 8;
    }
    let mut screens = Vec::new();
    for _ in 0..screen_count {
        let root = read32(buf, offset)?;
        let width = read16(buf, offset + 20)?.into();
        let height = read16(buf, offset + 22)?.into();
        let root_visual_id = read32(buf, offset + 32)?;
        let root_depth = read8(buf, offset + 38)?;
        let depth_count = read8(buf, offset + 39)?;
        let mut root_visual = None;
        offset += 40;
        for _ in 0..depth_count {
            let depth = read8(buf, offset)?;
            let visual_count = read16(buf, offset + 2)?;
            offset += 8;
            for _ in 0..visual_count {
                if depth == root_depth && read32(buf, offset)? == root_visual_id {
                    root_visual = Some(VisualInfo {
                        id: root_visual_id,
                        class: read8(buf, offset + 4)?,
                        bits_per_rgb: read8(buf, offset + 5)?,
                        red_mask: read32(buf, offset + 8)?,
                        green_mask: read32(buf, offset + 12)?,
                        blue_mask: read32(buf, offset + 16)?,
                    });
                }
                offset += 24;
            }
        }
        screens.push(ScreenInfo { root, width, height, root_depth, root_visual });
    }
    Ok(SetupResponse::Success(SetupInfo {
        protocol_major: read16(buf, 2)?,
        protocol_minor: read16(buf, 4)?,
        resource_id_base: read32(buf, 12)?,
        resource_id_mask: read32(buf, 16)?,
        maximum_request_length: read16(buf, 26)?.into(),
        image_byte_order: if read8(buf, 30)? == 0 { ImageByteOrder::Lsb } else { ImageByteOrder::Msb },
        min_keycode: read8(buf, 34)?,
        max_keycode: read8(buf, 35)?,
        pixmap_formats,
        vendor: to_latin1(range(buf, 40, 40 + vendor_length)),
        screens,
    }))
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

/// InternAtom (TS default for `only_if_exists`: false).
pub fn encode_intern_atom(name: &str, only_if_exists: bool) -> Vec<u8> {
    request(opcode::INTERN_ATOM, only_if_exists.into(), &name_body(name))
}

/// GetProperty; offset and length in 32-bit units (TS default for `del`: false).
pub fn encode_get_property(window: u32, property: u32, r#type: u32, long_offset: u32, long_length: u32, del: bool) -> Vec<u8> {
    request(opcode::GET_PROPERTY, del.into(), &longs(&[window, property, r#type, long_offset, long_length]))
}

/// ChangeWindowAttributes setting only the event mask.
pub fn encode_select_input(window: u32, event_mask: u32) -> Vec<u8> {
    request(opcode::CHANGE_WINDOW_ATTRIBUTES, 0, &longs(&[window, CW_EVENT_MASK, event_mask]))
}

/// GetGeometry.
pub fn encode_get_geometry(drawable: u32) -> Vec<u8> {
    request(opcode::GET_GEOMETRY, 0, &longs(&[drawable]))
}

/// GetInputFocus.
pub fn encode_get_input_focus() -> Vec<u8> {
    request(opcode::GET_INPUT_FOCUS, 0, &[])
}

/// QueryExtension.
pub fn encode_query_extension(name: &str) -> Vec<u8> {
    request(opcode::QUERY_EXTENSION, 0, &name_body(name))
}

/// A 32-byte ClientMessage event, format 32, carrying up to five 32-bit values; more fail.
pub fn encode_client_message(window: u32, r#type: u32, data: &[u32]) -> rt::Result<Vec<u8>> {
    if data.len() > 5 {
        return Err(Error::new("ClientMessage carries at most five 32-bit values"));
    }
    let mut event = vec![event_code::CLIENT_MESSAGE, 32, 0, 0];
    event.extend(longs(&[window, r#type]));
    event.extend(longs(data));
    event.resize(32, 0);
    Ok(event)
}

/// SendEvent; `event` must be 32 bytes.
pub fn encode_send_event(propagate: bool, destination: u32, event_mask: u32, event: &[u8]) -> rt::Result<Vec<u8>> {
    if event.len() != 32 {
        return Err(Error::new("SendEvent needs a 32-byte event"));
    }
    let mut body = longs(&[destination, event_mask]);
    body.extend_from_slice(event);
    Ok(request(opcode::SEND_EVENT, propagate.into(), &body))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CreateWindowValues {
    /// InputOutput windows only.
    pub background_pixel: Option<u32>,
    pub override_redirect: Option<bool>,
    pub event_mask: Option<u32>,
}

/// CreateWindow with the parent's depth and visual and no border (an InputOnly window needs exactly that). Only the attributes
/// in `values` are set.
pub fn encode_create_window(wid: u32, parent: u32, rect: &DesktopRect, window_class: u16, values: &CreateWindowValues) -> rt::Result<Vec<u8>> {
    let mut list = Vec::new();
    let mut mask = 0;
    // The value list is in mask-bit order.
    if let Some(background_pixel) = values.background_pixel {
        mask |= CW_BACK_PIXEL;
        list.push(background_pixel);
    }
    if let Some(override_redirect) = values.override_redirect {
        mask |= CW_OVERRIDE_REDIRECT;
        list.push(override_redirect.into());
    }
    if let Some(event_mask) = values.event_mask {
        mask |= CW_EVENT_MASK;
        list.push(event_mask);
    }
    let mut body = longs(&[wid, parent]);
    body.extend(int16(rect.x)?);
    body.extend(int16(rect.y)?);
    body.extend(uint16(rect.width)?);
    body.extend(uint16(rect.height)?);
    body.extend([0, 0]); // border-width
    body.extend(window_class.to_le_bytes());
    body.extend(longs(&[0, mask])); // visual: CopyFromParent
    body.extend(longs(&list));
    Ok(request(opcode::CREATE_WINDOW, 0, &body))
}

/// ChangeProperty; `format` is 8, 16 or 32, and `data` holds `data.len() / (format / 8)` items (a part of one fails).
pub fn encode_change_property(mode: u8, window: u32, property: u32, r#type: u32, format: u8, data: &[u8]) -> rt::Result<Vec<u8>> {
    let unit = usize::from(format / 8).max(1);
    if data.len() % unit != 0 {
        return Err(Error::new(format!("ChangeProperty: {} bytes is not a whole number of format-{format} items", data.len())));
    }
    let mut body = longs(&[window, property, r#type]);
    body.extend([format, 0, 0, 0]);
    body.extend(longs(&[(data.len() / unit) as u32]));
    body.extend_from_slice(data);
    // The one request whose size the caller decides: its length field holds 16 bits.
    uint16((4 + body.len().next_multiple_of(4)) as i64 / 4)?;
    Ok(request(opcode::CHANGE_PROPERTY, mode, &body))
}

/// DeleteProperty.
pub fn encode_delete_property(window: u32, property: u32) -> Vec<u8> {
    request(opcode::DELETE_PROPERTY, 0, &longs(&[window, property]))
}

/// SetSelectionOwner.
pub fn encode_set_selection_owner(owner: u32, selection: u32, time: u32) -> Vec<u8> {
    request(opcode::SET_SELECTION_OWNER, 0, &longs(&[owner, selection, time]))
}

/// GetSelectionOwner.
pub fn encode_get_selection_owner(selection: u32) -> Vec<u8> {
    request(opcode::GET_SELECTION_OWNER, 0, &longs(&[selection]))
}

/// ConvertSelection.
pub fn encode_convert_selection(requestor: u32, selection: u32, target: u32, property: u32, time: u32) -> Vec<u8> {
    request(opcode::CONVERT_SELECTION, 0, &longs(&[requestor, selection, target, property, time]))
}

/// A 32-byte SelectionNotify event (sent with SendEvent to answer a SelectionRequest); `property` [`NONE`] refuses it.
pub fn encode_selection_notify(time: u32, requestor: u32, selection: u32, target: u32, property: u32) -> Vec<u8> {
    let mut event = vec![event_code::SELECTION_NOTIFY, 0, 0, 0];
    event.extend(longs(&[time, requestor, selection, target, property]));
    event.resize(32, 0);
    event
}

/// QueryPointer.
pub fn encode_query_pointer(window: u32) -> Vec<u8> {
    request(opcode::QUERY_POINTER, 0, &longs(&[window]))
}

/// TranslateCoordinates.
pub fn encode_translate_coordinates(source: u32, destination: u32, x: i64, y: i64) -> rt::Result<Vec<u8>> {
    let mut body = longs(&[source, destination]);
    body.extend(int16(x)?);
    body.extend(int16(y)?);
    Ok(request(opcode::TRANSLATE_COORDINATES, 0, &body))
}

/// GetImage in an [`image_format`]; `plane_mask` defaults to every plane.
pub fn encode_get_image(format: u8, drawable: u32, rect: &DesktopRect, plane_mask: Option<u32>) -> rt::Result<Vec<u8>> {
    let mut body = longs(&[drawable]);
    body.extend(int16(rect.x)?);
    body.extend(int16(rect.y)?);
    body.extend(uint16(rect.width)?);
    body.extend(uint16(rect.height)?);
    body.extend(longs(&[plane_mask.unwrap_or(0xffff_ffff)]));
    Ok(request(opcode::GET_IMAGE, format, &body))
}

/// GetKeyboardMapping for `count` keycodes; a count outside 0…255 (a server's inverted keycode range) fails.
pub fn encode_get_keyboard_mapping(first_keycode: u8, count: i64) -> rt::Result<Vec<u8>> {
    Ok(request(opcode::GET_KEYBOARD_MAPPING, 0, &[first_keycode, uint8(count)?, 0, 0]))
}

/// ChangeKeyboardMapping for `keysyms.len() / keysyms_per_keycode` keycodes from `first_keycode` (0 is NoSymbol).
pub fn encode_change_keyboard_mapping(first_keycode: u8, keysyms_per_keycode: u8, keysyms: &[u32]) -> rt::Result<Vec<u8>> {
    let per_keycode = usize::from(keysyms_per_keycode);
    if per_keycode < 1 || keysyms.len() % per_keycode != 0 {
        return Err(Error::new("ChangeKeyboardMapping: keysyms do not fill whole keycodes"));
    }
    let mut body = vec![first_keycode, keysyms_per_keycode, 0, 0];
    body.extend(longs(keysyms));
    Ok(request(opcode::CHANGE_KEYBOARD_MAPPING, uint8((keysyms.len() / per_keycode) as i64)?, &body))
}

/// GetModifierMapping.
pub fn encode_get_modifier_mapping() -> Vec<u8> {
    request(opcode::GET_MODIFIER_MAPPING, 0, &[])
}

// ---------------------------------------------------------------------------
// Server messages: framing, replies, errors, events
// ---------------------------------------------------------------------------

/// Byte length of the server message at the start of `buf` (needs ≥ 32 bytes), or `None` if short.
pub fn server_message_length(buf: &[u8]) -> Option<i64> {
    if buf.len() < 32 {
        return None;
    }
    let first = u8_at(buf, 0);
    // Replies and GenericEvents carry an extra length (in 4-byte units) after the 32-byte header.
    if first == 1 || first & 0x7f == event_code::GENERIC_EVENT {
        return Some(32 + i64::from(u32_at(buf, 4)) * 4);
    }
    Some(32)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct XErrorInfo {
    pub code: u8,
    pub sequence: u16,
    pub bad_value: u32,
    pub minor_opcode: u16,
    pub major_opcode: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PropertyNotifyEvent {
    pub sequence: u16,
    /// Delivered by a client's SendEvent.
    pub sent: bool,
    pub window: u32,
    pub atom: u32,
    pub time: u32,
    pub deleted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfigureNotifyEvent {
    pub sequence: u16,
    pub sent: bool,
    pub event: u32,
    pub window: u32,
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DestroyNotifyEvent {
    pub sequence: u16,
    pub sent: bool,
    pub event: u32,
    pub window: u32,
}

/// The `type` of an [`InputEvent`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InputEventType {
    KeyPress,
    KeyRelease,
    ButtonPress,
    ButtonRelease,
}

/// A key or button press or release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputEvent {
    pub r#type: InputEventType,
    pub sequence: u16,
    pub sent: bool,
    /// The keycode or button.
    pub detail: u8,
    pub time: u32,
    pub root: u32,
    pub event: u32,
    pub child: u32,
    pub root_x: i64,
    pub root_y: i64,
    pub event_x: i64,
    pub event_y: i64,
    /// Modifier and button state before the event.
    pub state: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectionClearEvent {
    pub sequence: u16,
    pub sent: bool,
    pub time: u32,
    pub owner: u32,
    pub selection: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectionRequestEvent {
    pub sequence: u16,
    pub sent: bool,
    pub time: u32,
    pub owner: u32,
    pub requestor: u32,
    pub selection: u32,
    pub target: u32,
    /// [`NONE`] from obsolete clients (the target is the property then).
    pub property: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectionNotifyEvent {
    pub sequence: u16,
    pub sent: bool,
    pub time: u32,
    pub requestor: u32,
    pub selection: u32,
    pub target: u32,
    pub property: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MappingNotifyEvent {
    pub sequence: u16,
    pub sent: bool,
    /// One of [`mapping_request`].
    pub request: u8,
    pub first_keycode: u8,
    pub count: u8,
}

/// Anything without a decoder here, extension events included.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OtherEvent {
    pub code: u8,
    pub sequence: u16,
    pub sent: bool,
    /// The whole event, for an extension's decoder: a copy, never a view into a larger read.
    pub data: Bytes,
}

/// An event (TS: tagged by `type`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum XEvent {
    PropertyNotify(PropertyNotifyEvent),
    ConfigureNotify(ConfigureNotifyEvent),
    DestroyNotify(DestroyNotifyEvent),
    /// `KeyPress`, `KeyRelease`, `ButtonPress` and `ButtonRelease`.
    Input(InputEvent),
    SelectionClear(SelectionClearEvent),
    SelectionRequest(SelectionRequestEvent),
    SelectionNotify(SelectionNotifyEvent),
    MappingNotify(MappingNotifyEvent),
    Other(OtherEvent),
}

/// One framed message from the server (TS: tagged by `kind`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerMessage {
    /// `data` is the whole message, a view of what was decoded.
    Reply { sequence: u16, data: Bytes },
    Error(XErrorInfo),
    Event(XEvent),
}

/// Decode one framed message (at least 32 bytes).
pub fn decode_server_message(buf: &Bytes) -> ServerMessage {
    let sequence = u16_at(buf, 2);
    match u8_at(buf, 0) {
        0 => ServerMessage::Error(XErrorInfo {
            code: u8_at(buf, 1),
            sequence,
            bad_value: u32_at(buf, 4),
            minor_opcode: u16_at(buf, 8),
            major_opcode: u8_at(buf, 10),
        }),
        1 => ServerMessage::Reply { sequence, data: buf.clone() },
        _ => ServerMessage::Event(decode_event(buf)),
    }
}

/// Decode one event (at least 32 bytes).
pub fn decode_event(buf: &[u8]) -> XEvent {
    let code = u8_at(buf, 0) & 0x7f;
    let sent = u8_at(buf, 0) & 0x80 != 0;
    let sequence = u16_at(buf, 2);
    match code {
        event_code::PROPERTY_NOTIFY => XEvent::PropertyNotify(PropertyNotifyEvent {
            sequence,
            sent,
            window: u32_at(buf, 4),
            atom: u32_at(buf, 8),
            time: u32_at(buf, 12),
            deleted: u8_at(buf, 16) == 1,
        }),
        event_code::CONFIGURE_NOTIFY => XEvent::ConfigureNotify(ConfigureNotifyEvent {
            sequence,
            sent,
            event: u32_at(buf, 4),
            window: u32_at(buf, 8),
            x: i16_at(buf, 16),
            y: i16_at(buf, 18),
            width: u16_at(buf, 20).into(),
            height: u16_at(buf, 22).into(),
        }),
        event_code::DESTROY_NOTIFY => XEvent::DestroyNotify(DestroyNotifyEvent { sequence, sent, event: u32_at(buf, 4), window: u32_at(buf, 8) }),
        event_code::KEY_PRESS | event_code::KEY_RELEASE | event_code::BUTTON_PRESS | event_code::BUTTON_RELEASE => XEvent::Input(InputEvent {
            r#type: match code {
                event_code::KEY_PRESS => InputEventType::KeyPress,
                event_code::KEY_RELEASE => InputEventType::KeyRelease,
                event_code::BUTTON_PRESS => InputEventType::ButtonPress,
                _ => InputEventType::ButtonRelease,
            },
            sequence,
            sent,
            detail: u8_at(buf, 1),
            time: u32_at(buf, 4),
            root: u32_at(buf, 8),
            event: u32_at(buf, 12),
            child: u32_at(buf, 16),
            root_x: i16_at(buf, 20),
            root_y: i16_at(buf, 22),
            event_x: i16_at(buf, 24),
            event_y: i16_at(buf, 26),
            state: u16_at(buf, 28),
        }),
        event_code::SELECTION_CLEAR => {
            XEvent::SelectionClear(SelectionClearEvent { sequence, sent, time: u32_at(buf, 4), owner: u32_at(buf, 8), selection: u32_at(buf, 12) })
        }
        event_code::SELECTION_REQUEST => XEvent::SelectionRequest(SelectionRequestEvent {
            sequence,
            sent,
            time: u32_at(buf, 4),
            owner: u32_at(buf, 8),
            requestor: u32_at(buf, 12),
            selection: u32_at(buf, 16),
            target: u32_at(buf, 20),
            property: u32_at(buf, 24),
        }),
        event_code::SELECTION_NOTIFY => XEvent::SelectionNotify(SelectionNotifyEvent {
            sequence,
            sent,
            time: u32_at(buf, 4),
            requestor: u32_at(buf, 8),
            selection: u32_at(buf, 12),
            target: u32_at(buf, 16),
            property: u32_at(buf, 20),
        }),
        event_code::MAPPING_NOTIFY => {
            XEvent::MappingNotify(MappingNotifyEvent { sequence, sent, request: u8_at(buf, 4), first_keycode: u8_at(buf, 5), count: u8_at(buf, 6) })
        }
        _ => XEvent::Other(OtherEvent { code, sequence, sent, data: Bytes::copy_from_slice(buf) }),
    }
}

/// The atom.
pub fn decode_intern_atom_reply(reply: &[u8]) -> u32 {
    u32_at(reply, 8)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GetPropertyReply {
    /// 8, 16 or 32; 0 when the property does not exist.
    pub format: u8,
    /// 0 ([`NONE`]) when the property does not exist.
    pub r#type: u32,
    pub bytes_after: u32,
    /// A copy, not a view of the reply.
    pub value: Bytes,
}

/// One chunk of a property.
pub fn decode_get_property_reply(reply: &[u8]) -> GetPropertyReply {
    let format = u8_at(reply, 1);
    let items = u32_at(reply, 16) as usize;
    GetPropertyReply {
        format,
        r#type: u32_at(reply, 8),
        bytes_after: u32_at(reply, 12),
        value: Bytes::copy_from_slice(range(reply, 32, 32 + items * usize::from(format) / 8)),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueryExtensionReply {
    pub present: bool,
    pub major_opcode: u8,
    pub first_event: u8,
    pub first_error: u8,
}

/// Whether the extension is there, and its codes.
pub fn decode_query_extension_reply(reply: &[u8]) -> QueryExtensionReply {
    QueryExtensionReply { present: u8_at(reply, 8) == 1, major_opcode: u8_at(reply, 9), first_event: u8_at(reply, 10), first_error: u8_at(reply, 11) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GeometryReply {
    pub root: u32,
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
}

/// A drawable's geometry, relative to its parent.
pub fn decode_get_geometry_reply(reply: &[u8]) -> GeometryReply {
    GeometryReply {
        root: u32_at(reply, 8),
        x: i16_at(reply, 12),
        y: i16_at(reply, 14),
        width: u16_at(reply, 16).into(),
        height: u16_at(reply, 18).into(),
    }
}

/// The owner window, or [`NONE`].
pub fn decode_get_selection_owner_reply(reply: &[u8]) -> u32 {
    u32_at(reply, 8)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueryPointerReply {
    pub same_screen: bool,
    pub root: u32,
    pub child: u32,
    pub root_x: i64,
    pub root_y: i64,
    pub win_x: i64,
    pub win_y: i64,
    pub mask: u16,
}

/// Where the pointer is, and the modifier and button state.
pub fn decode_query_pointer_reply(reply: &[u8]) -> QueryPointerReply {
    QueryPointerReply {
        same_screen: u8_at(reply, 1) == 1,
        root: u32_at(reply, 8),
        child: u32_at(reply, 12),
        root_x: i16_at(reply, 16),
        root_y: i16_at(reply, 18),
        win_x: i16_at(reply, 20),
        win_y: i16_at(reply, 22),
        mask: u16_at(reply, 24),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TranslateCoordinatesReply {
    pub same_screen: bool,
    pub child: u32,
    pub x: i64,
    pub y: i64,
}

/// The translated position.
pub fn decode_translate_coordinates_reply(reply: &[u8]) -> TranslateCoordinatesReply {
    TranslateCoordinatesReply { same_screen: u8_at(reply, 1) == 1, child: u32_at(reply, 8), x: i16_at(reply, 12), y: i16_at(reply, 14) }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GetImageReply {
    pub depth: u8,
    pub visual: u32,
    /// The image bytes (a view into the reply, not a copy).
    pub data: Bytes,
}

/// An image's depth, visual and bytes.
pub fn decode_get_image_reply(reply: &Bytes) -> GetImageReply {
    let end = (32 + u32_at(reply, 4) as usize * 4).min(reply.len());
    GetImageReply { depth: u8_at(reply, 1), visual: u32_at(reply, 8), data: reply.slice(32.min(end)..end) }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyboardMapping {
    pub keysyms_per_keycode: u8,
    /// `keysyms_per_keycode` keysyms per keycode, from the requested first keycode on; 0 is NoSymbol.
    pub keysyms: Vec<u32>,
}

/// The keysyms; fails when the reply is shorter than it declares.
pub fn decode_get_keyboard_mapping_reply(reply: &[u8]) -> rt::Result<KeyboardMapping> {
    let count = read32(reply, 4)? as usize;
    let keysyms = (0..count).map(|i| read32(reply, 32 + i * 4)).collect::<rt::Result<_>>()?;
    Ok(KeyboardMapping { keysyms_per_keycode: read8(reply, 1)?, keysyms })
}

/// The eight modifier rows (Shift, Lock, Control, Mod1…Mod5), each the keycodes that set it (0 entries dropped); fails when the
/// reply is shorter than it declares.
pub fn decode_get_modifier_mapping_reply(reply: &[u8]) -> rt::Result<Vec<Vec<u8>>> {
    let per_modifier = usize::from(read8(reply, 1)?);
    let mut rows = Vec::with_capacity(8);
    for modifier in 0..8 {
        let mut row = Vec::new();
        for i in 0..per_modifier {
            let keycode = read8(reply, 32 + modifier * per_modifier + i)?;
            if keycode != 0 {
                row.push(keycode);
            }
        }
        rows.push(row);
    }
    Ok(rows)
}

// ---------------------------------------------------------------------------
// Property value helpers
// ---------------------------------------------------------------------------

/// Format-32 values (CARDINAL, WINDOW, ATOM lists).
pub fn property_uint32s(value: &[u8]) -> Vec<u32> {
    value.chunks_exact(4).map(|item| u32_at(item, 0)).collect()
}

/// How [`property_strings`] reads a value's bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropertyEncoding {
    Utf8,
    Latin1,
}

/// NUL-separated format-8 strings (e.g. WM_CLASS); a trailing NUL does not add an empty entry.
pub fn property_strings(value: &[u8], encoding: PropertyEncoding) -> Vec<String> {
    let text = match encoding {
        PropertyEncoding::Utf8 => to_utf8(value),
        PropertyEncoding::Latin1 => to_latin1(value),
    };
    let mut parts: Vec<String> = text.split('\0').map(str::to_owned).collect();
    if parts.len() > 1 && parts.last().is_some_and(String::is_empty) {
        parts.pop();
    }
    parts
}

#[cfg(test)]
#[path = "protocol_test.rs"]
mod protocol_test;
