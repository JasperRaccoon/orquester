//! Rust-only checks of html_render.rs; the port of html-render.test.ts is in orq-api-agent-chat-8.
use super::*;

/// The injected markup is TS's byte for byte: the stock theme, the base CSS and the script are pinned by the hash of what
/// `injectHtmlRenderBootstrap("")` returns there.
#[test]
fn the_injected_markup_is_the_same_bytes_as_in_ts() {
    assert_eq!(rt::crypto::sha256_hex(inject_html_render_bootstrap("")), "c4ff561283a3009a4465de1d61a30103a116569990a9c43bfac2d10f46113004");
}

/// Inert markup before the head is blanked in UTF-16 units: the insertion point does not drift on text outside ASCII, an end
/// tag matches in any case, and an element or comment left open swallows the rest of the page.
#[test]
fn the_insertion_point_survives_text_outside_ascii_and_open_elements() {
    let out = inject_html_render_bootstrap("");
    let markup = out.strip_prefix("<!doctype html><head>").and_then(|out| out.strip_suffix("</head>")).unwrap();
    for (before, after) in [
        ("<!-- 😀é <head> --><html><HEAD lang=\"ñ😀\">", "x😀</head>"),
        ("<SCRIPT>'😀<head>'</ScRiPt\n ><head>", "a"),
        ("<template>é<template><head></template><head></template><head>", "ok"),
    ] {
        assert_eq!(inject_html_render_bootstrap(&format!("{before}{after}")), format!("{before}{markup}{after}"));
    }
    for page in ["<script>'<head>'", "<!-- open <head>", "<plaintext><head>", "<template><head>"] {
        assert_eq!(inject_html_render_bootstrap(page), format!("<!doctype html><head>{markup}</head>{page}"));
    }
}
