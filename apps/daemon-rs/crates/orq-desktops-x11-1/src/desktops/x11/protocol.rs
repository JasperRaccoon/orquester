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

/// The version a QueryVersion / GetVersion reply of an extension carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtensionVersion {
    pub major: u32,
    pub minor: u32,
}

/// An extension request, its body padded to 4 bytes: `major` is the extension opcode, `minor` the header data byte.
pub fn extension_request(major: u8, minor: u8, body: &[u8]) -> Vec<u8> {
    let _ = (major, minor, body);
    todo!()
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
    let _ = auth;
    todo!()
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
    let _ = header;
    todo!()
}

/// The setup response; fails on an unknown status or a body shorter than it declares.
pub fn decode_setup_response(buf: &[u8]) -> rt::Result<SetupResponse> {
    let _ = buf;
    todo!()
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

/// InternAtom (TS default for `only_if_exists`: false).
pub fn encode_intern_atom(name: &str, only_if_exists: bool) -> Vec<u8> {
    let _ = (name, only_if_exists);
    todo!()
}

/// GetProperty; offset and length in 32-bit units (TS default for `del`: false).
pub fn encode_get_property(window: u32, property: u32, r#type: u32, long_offset: u32, long_length: u32, del: bool) -> Vec<u8> {
    let _ = (window, property, r#type, long_offset, long_length, del);
    todo!()
}

/// ChangeWindowAttributes setting only the event mask.
pub fn encode_select_input(window: u32, event_mask: u32) -> Vec<u8> {
    let _ = (window, event_mask);
    todo!()
}

/// GetGeometry.
pub fn encode_get_geometry(drawable: u32) -> Vec<u8> {
    let _ = drawable;
    todo!()
}

/// GetInputFocus.
pub fn encode_get_input_focus() -> Vec<u8> {
    todo!()
}

/// QueryExtension.
pub fn encode_query_extension(name: &str) -> Vec<u8> {
    let _ = name;
    todo!()
}

/// A 32-byte ClientMessage event, format 32, carrying up to five 32-bit values; more fail.
pub fn encode_client_message(window: u32, r#type: u32, data: &[u32]) -> rt::Result<Vec<u8>> {
    let _ = (window, r#type, data);
    todo!()
}

/// SendEvent; `event` must be 32 bytes.
pub fn encode_send_event(propagate: bool, destination: u32, event_mask: u32, event: &[u8]) -> rt::Result<Vec<u8>> {
    let _ = (propagate, destination, event_mask, event);
    todo!()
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
    let _ = (wid, parent, rect, window_class, values);
    todo!()
}

/// ChangeProperty; `format` is 8, 16 or 32, and `data` holds `data.len() / (format / 8)` items (a part of one fails).
pub fn encode_change_property(mode: u8, window: u32, property: u32, r#type: u32, format: u8, data: &[u8]) -> rt::Result<Vec<u8>> {
    let _ = (mode, window, property, r#type, format, data);
    todo!()
}

/// DeleteProperty.
pub fn encode_delete_property(window: u32, property: u32) -> Vec<u8> {
    let _ = (window, property);
    todo!()
}

/// SetSelectionOwner.
pub fn encode_set_selection_owner(owner: u32, selection: u32, time: u32) -> Vec<u8> {
    let _ = (owner, selection, time);
    todo!()
}

/// GetSelectionOwner.
pub fn encode_get_selection_owner(selection: u32) -> Vec<u8> {
    let _ = selection;
    todo!()
}

/// ConvertSelection.
pub fn encode_convert_selection(requestor: u32, selection: u32, target: u32, property: u32, time: u32) -> Vec<u8> {
    let _ = (requestor, selection, target, property, time);
    todo!()
}

/// A 32-byte SelectionNotify event (sent with SendEvent to answer a SelectionRequest); `property` [`NONE`] refuses it.
pub fn encode_selection_notify(time: u32, requestor: u32, selection: u32, target: u32, property: u32) -> Vec<u8> {
    let _ = (time, requestor, selection, target, property);
    todo!()
}

/// QueryPointer.
pub fn encode_query_pointer(window: u32) -> Vec<u8> {
    let _ = window;
    todo!()
}

/// TranslateCoordinates.
pub fn encode_translate_coordinates(source: u32, destination: u32, x: i64, y: i64) -> rt::Result<Vec<u8>> {
    let _ = (source, destination, x, y);
    todo!()
}

/// GetImage in an [`image_format`]; `plane_mask` defaults to every plane.
pub fn encode_get_image(format: u8, drawable: u32, rect: &DesktopRect, plane_mask: Option<u32>) -> rt::Result<Vec<u8>> {
    let _ = (format, drawable, rect, plane_mask);
    todo!()
}

/// GetKeyboardMapping for `count` keycodes; a count outside 0…255 (a server's inverted keycode range) fails.
pub fn encode_get_keyboard_mapping(first_keycode: u8, count: i64) -> rt::Result<Vec<u8>> {
    let _ = (first_keycode, count);
    todo!()
}

/// ChangeKeyboardMapping for `keysyms.len() / keysyms_per_keycode` keycodes from `first_keycode` (0 is NoSymbol).
pub fn encode_change_keyboard_mapping(first_keycode: u8, keysyms_per_keycode: u8, keysyms: &[u32]) -> rt::Result<Vec<u8>> {
    let _ = (first_keycode, keysyms_per_keycode, keysyms);
    todo!()
}

/// GetModifierMapping.
pub fn encode_get_modifier_mapping() -> Vec<u8> {
    todo!()
}

// ---------------------------------------------------------------------------
// Server messages: framing, replies, errors, events
// ---------------------------------------------------------------------------

/// Byte length of the server message at the start of `buf` (needs ≥ 32 bytes), or `None` if short.
pub fn server_message_length(buf: &[u8]) -> Option<i64> {
    let _ = buf;
    todo!()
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
    let _ = buf;
    todo!()
}

/// Decode one event (at least 32 bytes).
pub fn decode_event(buf: &[u8]) -> XEvent {
    let _ = buf;
    todo!()
}

/// The atom.
pub fn decode_intern_atom_reply(reply: &[u8]) -> u32 {
    let _ = reply;
    todo!()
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
    let _ = reply;
    todo!()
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
    let _ = reply;
    todo!()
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
    let _ = reply;
    todo!()
}

/// The owner window, or [`NONE`].
pub fn decode_get_selection_owner_reply(reply: &[u8]) -> u32 {
    let _ = reply;
    todo!()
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
    let _ = reply;
    todo!()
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
    let _ = reply;
    todo!()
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
    let _ = reply;
    todo!()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyboardMapping {
    pub keysyms_per_keycode: u8,
    /// `keysyms_per_keycode` keysyms per keycode, from the requested first keycode on; 0 is NoSymbol.
    pub keysyms: Vec<u32>,
}

/// The keysyms; fails when the reply is shorter than it declares.
pub fn decode_get_keyboard_mapping_reply(reply: &[u8]) -> rt::Result<KeyboardMapping> {
    let _ = reply;
    todo!()
}

/// The eight modifier rows (Shift, Lock, Control, Mod1…Mod5), each the keycodes that set it (0 entries dropped); fails when the
/// reply is shorter than it declares.
pub fn decode_get_modifier_mapping_reply(reply: &[u8]) -> rt::Result<Vec<Vec<u8>>> {
    let _ = reply;
    todo!()
}

// ---------------------------------------------------------------------------
// Property value helpers
// ---------------------------------------------------------------------------

/// Format-32 values (CARDINAL, WINDOW, ATOM lists).
pub fn property_uint32s(value: &[u8]) -> Vec<u32> {
    let _ = value;
    todo!()
}

/// How [`property_strings`] reads a value's bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropertyEncoding {
    Utf8,
    Latin1,
}

/// NUL-separated format-8 strings (e.g. WM_CLASS); a trailing NUL does not add an empty entry.
pub fn property_strings(value: &[u8], encoding: PropertyEncoding) -> Vec<String> {
    let _ = (value, encoding);
    todo!()
}
