import assert from "node:assert/strict";
import test from "node:test";
import { correctTranscript, insertTranscript, readVoicePreferences } from "./preferences";

test("dictation preserves accents, spelling, and text on both sides of a selection", () => {
  const text = correctTranscript("  Corrige el código de orquester y c++. ", "Orquester\nC++");
  const applied = insertTranscript("Please replace this now.", 7, 19, text);
  assert.equal(applied.text, "Please Corrige el código de Orquester y C++. now.");
  assert.equal(applied.text.slice(applied.cursor), " now.");
  assert.equal(insertTranscript("¿?", 1, 1, "Qué tal").text, "¿Qué tal?");
  assert.equal(insertTranscript("oneTwo", 3, 3, "and").text, "one and Two");
});

test("dictionary aliases are literal, longest first, with no cascading replacements inside words", () => {
  assert.equal(correctTranscript("tres code, tres, estresado, nodeXjs", "T3 = tres\nT3 Code = tres code\nNode.js"),
    "T3 Code, T3, estresado, nodeXjs");
});

test("only supported stored voice preferences can override automatic language detection", () => {
  const prefs = readVoicePreferences({ language: "translate", model: "__proto__", enabled: 0, shortcut: "hold" });
  assert.equal(prefs.language, "auto");
  assert.equal(prefs.model, "nemotron");
  assert.equal(prefs.shortcut, "hold");
  assert.equal(readVoicePreferences({ language: "es" }).language, "es");
});

test("filler cleanup is opt-in and keeps Spanish words and code identifiers", () => {
  const spoken = "Umm, corrige este error en hmm_count, ehm, ahora.";
  assert.equal(correctTranscript(spoken, ""), spoken);
  assert.equal(correctTranscript(spoken, "", true), "corrige este error en hmm_count, ahora.");
});
