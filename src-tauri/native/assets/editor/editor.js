// The page the file editor shows: Monaco, the editor from Visual Studio Code, and nothing else.
// Orbit calls orbit.open / orbit.save / orbit.saved; the page answers through window.ipc.
"use strict";
const say = (m) => (window.ipc ? window.ipc.postMessage(JSON.stringify(m)) : console.log(JSON.stringify(m)));
const LANGUAGES = {
  properties: "properties", lang: "properties", ini: "ini", cfg: "ini", conf: "ini", toml: "ini",
  yml: "yaml", yaml: "yaml", json: "json", jsonc: "json", mcmeta: "json", json5: "javascript", snbt: "javascript",
  js: "javascript", ts: "typescript", kts: "kotlin", kt: "kotlin", java: "java", groovy: "java", zs: "java",
  bat: "bat", cmd: "bat", sh: "shell", ps1: "powershell", xml: "xml", html: "html", css: "css", md: "markdown", sql: "sql", py: "python", lua: "lua", log: "log",
};

require.config({ paths: { vs: "vs" } });
require(["vs/editor/editor.main"], () => {
  // only the JSON checker is on board; the others would look for files that aren't
  const off = { completionItems: false, hovers: false, documentSymbols: false, definitions: false, references: false, documentHighlights: false, rename: false, diagnostics: false, documentRangeFormattingEdits: false, documentFormattingEdits: false, signatureHelp: false, onTypeFormattingEdits: false, codeActions: false, inlayHints: false, links: false, colors: false, foldingRanges: false, selectionRanges: false };
  const { typescript, css, html, json } = monaco.languages;
  for (const d of [typescript?.typescriptDefaults, typescript?.javascriptDefaults, css?.cssDefaults, html?.htmlDefaults]) d?.setModeConfiguration(off);
  json?.jsonDefaults?.setDiagnosticsOptions({ validate: true, allowComments: true, comments: "ignore", trailingCommas: "ignore", enableSchemaRequest: false });
  monaco.languages.register({ id: "log" });
  monaco.languages.setMonarchTokensProvider("log", { tokenizer: { root: [
    [/^.*(ERROR|FATAL|SEVERE)\]?:.*$/, "log.error"], [/^(Caused by:|\s+at ).*$/, "log.error"], [/^.*WARN\]?:.*$/, "log.warn"], [/^\[[^\]]*\]/, "comment"],
  ] } });
  // Java's .properties: the shipped INI colours stop at dashes and apostrophes
  monaco.languages.register({ id: "properties" });
  monaco.languages.setLanguageConfiguration("properties", { comments: { lineComment: "#" } });
  monaco.languages.setMonarchTokensProvider("properties", { tokenizer: { root: [
    [/^\s*[#!].*$/, "comment"], [/^\s*(?:\\.|[^=:\s\\])+/, "key"], [/[=:]\s*(?=(true|false)\s*$)/, "delimiter", "@word"], [/[=:]\s*(?=-?\d+(\.\d+)?\s*$)/, "delimiter", "@number"], [/[=:]/, "delimiter", "@value"],
  ], word: [[/.*$/, "keyword", "@pop"]], number: [[/.*$/, "number", "@pop"]], value: [[/.+$/, "string", "@pop"], [/$/, "", "@pop"]] } });
  monaco.editor.defineTheme("orbit", {
    base: "vs-dark", inherit: true,
    rules: [{ token: "key", foreground: "9cdcfe" }, { token: "log.error", foreground: "ff6b6b" }, { token: "log.warn", foreground: "f5d28a" }],
    colors: {
      "editor.background": "#0e0f13", "editorGutter.background": "#0e0f13", "minimap.background": "#0e0f13", "editorStickyScroll.background": "#0e0f13",
      "editorLineNumber.foreground": "#5b5e66", "editorLineNumber.activeForeground": "#d5d7dc", "editor.lineHighlightBackground": "#ffffff0a", "editor.lineHighlightBorder": "#00000000",
      "editorWidget.background": "#1a1c22", "editorWidget.border": "#ffffff1a", "quickInput.background": "#1a1c22", "menu.background": "#1a1c22", "scrollbar.shadow": "#00000000",
      focusBorder: "#ffffff40",
    },
  });
  const editor = monaco.editor.create(document.getElementById("editor"), {
    model: null, theme: "orbit", automaticLayout: true, fontFamily: "'Cascadia Mono', Consolas, Menlo, monospace", fontSize: 13, lineHeight: 20,
    padding: { top: 10, bottom: 10 }, scrollBeyondLastLine: false, smoothScrolling: true, renderWhitespace: "selection", minimap: { enabled: true, renderCharacters: false },
    // a server's files are full of characters from everywhere, and nothing here is a program someone sent in
    unicodeHighlight: { ambiguousCharacters: false }, overviewRulerBorder: false, fixedOverflowWidgets: true, stickyScroll: { enabled: false },
  });
  let file = 0, kept = 0, was = false;
  // a log opens at its end, and stays there while the page finds its size
  let stick = false;
  const toEnd = () => { if (stick) editor.setScrollTop(editor.getScrollHeight(), monaco.editor.ScrollType.Immediate); };
  editor.onDidLayoutChange(toEnd); editor.onDidContentSizeChange(toEnd);
  for (const e of ["wheel", "pointerdown", "keydown"]) addEventListener(e, () => { stick = false; }, { capture: true, passive: true });
  const tell = () => {
    const now = !!editor.getModel() && editor.getModel().getAlternativeVersionId() !== kept;
    if (now !== was) { was = now; say({ is: "dirty", file, dirty: now }); }
  };
  const save = () => {
    const m = editor.getModel();
    if (m && !editor.getOption(monaco.editor.EditorOption.readOnly)) say({ is: "save", file, version: m.getAlternativeVersionId(), text: m.getValue() });
  };
  window.orbit = {
    open({ id, name, text, readOnly, atEnd }) {
      const old = editor.getModel();
      const ext = name.toLowerCase().split(".").pop();
      const model = monaco.editor.createModel(text, LANGUAGES[ext] ?? "plaintext");
      // YAML breaks on tabs
      model.updateOptions({ tabSize: ext === "yml" || ext === "yaml" ? 2 : 4, insertSpaces: true });
      model.detectIndentation(true, ext === "yml" || ext === "yaml" ? 2 : 4);
      file = id; kept = model.getAlternativeVersionId(); was = false;
      stick = false;
      editor.setModel(model);
      editor.updateOptions({ readOnly, wordWrap: ["txt", "md", "log"].includes(ext) ? "on" : "off" });
      old?.dispose();
      model.onDidChangeContent(tell);
      stick = atEnd;
      if (atEnd) editor.setPosition({ lineNumber: model.getLineCount(), column: 1 });
      else editor.setScrollTop(0, monaco.editor.ScrollType.Immediate);
      toEnd();
      editor.focus();
      say({ is: "open", file });
    },
    save,
    // the file changed on disk and had no changes here
    refresh(id, text) {
      const m = editor.getModel();
      if (id !== file || !m || was || m.getValue() === text) return;
      const state = editor.saveViewState();
      m.setValue(text); kept = m.getAlternativeVersionId();
      if (!stick) editor.restoreViewState(state);
      tell(); toEnd();
    },
    saved(id, version) { if (id === file) { kept = version; tell(); } },
    focus() { editor.focus(); },
  };
  editor.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyS, save);
  editor.addAction({ id: "orbit.wrap", label: "Word wrap on or off", keybindings: [monaco.KeyMod.Alt | monaco.KeyCode.KeyZ], contextMenuGroupId: "9_view",
    run: (e) => e.updateOptions({ wordWrap: e.getOption(monaco.editor.EditorOption.wordWrap) === "off" ? "on" : "off" }) });
  say({ is: "ready" });
});
