import { EditorView, basicSetup } from "codemirror";
import { EditorState, Compartment } from "@codemirror/state";
import { keymap } from "@codemirror/view";
import { indentWithTab } from "@codemirror/commands";
import { StreamLanguage } from "@codemirror/language";
import { markdown } from "@codemirror/lang-markdown";
import { javascript } from "@codemirror/lang-javascript";
import { json } from "@codemirror/lang-json";
import { css } from "@codemirror/lang-css";
import { html } from "@codemirror/lang-html";
import { rust } from "@codemirror/lang-rust";
import { python } from "@codemirror/lang-python";
import { xml } from "@codemirror/lang-xml";
import { yaml } from "@codemirror/lang-yaml";
import { toml } from "@codemirror/legacy-modes/mode/toml";

const languages = {
  markdown: () => markdown(),
  javascript: () => javascript(),
  typescript: () => javascript({ typescript: true }),
  json: () => json(),
  css: () => css(),
  html: () => html(),
  rust: () => rust(),
  python: () => python(),
  xml: () => xml(),
  yaml: () => yaml(),
  toml: () => StreamLanguage.define(toml),
};

// Mounts an editor in place of `textarea`; the text area keeps the value for the form.
export function mount(textarea, language, onChange) {
  const lang = new Compartment();
  const make = (name) => (languages[name] ? [languages[name]()] : []);
  const view = new EditorView({
    parent: textarea.parentNode,
    doc: textarea.value,
    extensions: [
      basicSetup,
      keymap.of([indentWithTab]),
      lang.of(make(language)),
      EditorView.updateListener.of((u) => {
        if (u.docChanged) {
          textarea.value = u.state.doc.toString();
          onChange?.();
        }
      }),
    ],
  });
  view.dom.classList.add("cm-host");
  textarea.after(view.dom);
  return {
    view,
    getValue: () => view.state.doc.toString(),
    setLanguage: (name) => view.dispatch({ effects: lang.reconfigure(make(name)) }),
    focus: () => view.focus(),
    dom: view.dom,
  };
}
