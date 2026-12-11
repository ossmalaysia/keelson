//! Design-system checks: no browser or network required.
use std::collections::BTreeMap;

const UI: &str = include_str!("../../../ui/index.html");

#[test]
fn ui_markdown_fields_render_safely_and_keep_the_source_editable() {
    let markdown = UI.split_once("function mdHref(").unwrap().1
        .split_once("// HTML shown as it renders").unwrap().0;
    for forbidden in ["innerHTML", "insertAdjacentHTML", "DOMParser", "srcdoc"] {
        assert!(!markdown.contains(forbidden), "Markdown uses {forbidden}");
    }
    for required in ["function mdParse(text)", "function mdRender(blocks)", "document.createElement(tag)",
        "document.createTextNode(s)", "setAttribute('start',b.start)", "value:'edit'", "ta.hidden=ta.readOnly=show",
        "mdRender(mdParse(ta.value))", "control:{el:box,control:ta}", "'html-source'",
        "ui.segmented({label:'How to show the text',options:[['preview','Preview'],['source','Source']],value:'preview'",
        "ui.el('div','md-view',[mode,preview,source])"] {
        assert!(markdown.contains(required), "Markdown is missing {required}");
    }
    for wiring in ["td.textContent=mdText(mdParse(s))", "format==='markdown'?mdText(mdParse(s))",
        "return markdownInput(f,String(val))", "return markdownView(s,f.title||f.label||k)",
        "d.format==='markdown'||", ".field-grid>.field:has(.md-editor){grid-column:1/-1",
        "i.closest('.md-editor')?.querySelector('[data-value=\"edit\"]').click();errs[x.field].setError"] {
        assert!(UI.contains(wiring), "Markdown is missing {wiring}");
    }
    let rule = |selector| declarations(UI.split_once(selector).unwrap().1.split_once('}').unwrap().0);
    let table = rule(".md table{");
    assert_eq!(table["width"], "auto");
    assert_eq!(table["max-width"], "none");
    let cells = rule(".md :where(th,td){");
    assert_eq!(cells["min-width"], "calc(2 * var(--space-8))");
    assert_eq!(cells["max-width"], "none");
    assert_eq!(cells["white-space"], "normal");
    assert_eq!(cells["overflow"], "visible");
    assert_eq!(rule(".md .md-table{")["overflow"], "auto");
    assert_eq!(rule(".md :where(h3,h4,h5,h6){")["margin"], "var(--space-5) 0 var(--space-2)");
}

fn tokens() -> &'static str {
    UI.split_once("/* tokens:start").unwrap().1.split_once("/* tokens:end */").unwrap().0
}

fn declarations(body: &str) -> BTreeMap<&str, &str> {
    // Strip CSS comments before splitting declarations.
    body.split(';').filter_map(|part| {
        let part = part.rsplit("*/").next().unwrap().trim();
        part.split_once(':').map(|(k, v)| (k.trim(), v.trim()))
    }).collect()
}

fn block(selector: &str) -> BTreeMap<&'static str, &'static str> {
    declarations(tokens().split_once(selector).unwrap().1.split_once('}').unwrap().0)
}

#[test]
fn ui_has_one_token_block() {
    assert_eq!(UI.matches("tokens:start").count(), 1);
    assert_eq!(UI.matches("tokens:end").count(), 1);
    let style = UI.find("<style>").unwrap();
    let start = UI.find("tokens:start").unwrap();
    let end = UI.find("tokens:end").unwrap();
    assert!(style < start && start < end && end < UI.find("</style>").unwrap());
}

fn has_colour(s: &str) -> bool {
    if ["rgb(", "rgba(", "hsl(", "hsla("].iter().any(|v| s.contains(v)) { return true; }
    s.char_indices().any(|(i, c)| {
        if c != '#' || s[..i].ends_with('&') { return false; }
        let rest = &s[i + 1..];
        let n = rest.bytes().take_while(u8::is_ascii_hexdigit).count();
        (3..=8).contains(&n) && !rest[n..].starts_with(|c: char| c.is_alphanumeric() || c == '_')
    })
}

#[test]
fn ui_colours_only_in_tokens() {
    let css = UI.split_once("<style>").unwrap().1.split_once("</style>").unwrap().0;
    let before = css.split_once("/* tokens:start").unwrap().0;
    let after = css.split_once("/* tokens:end */").unwrap().1;
    // No current CSS or JS-string offenders need an allow-list. Theme-colour
    // meta attributes are deliberately outside this CSS/JS-only check.
    assert!(!has_colour(before) && !has_colour(after));
    for script in UI.split("<script").skip(1) {
        let script = script.split_once('>').unwrap().1.split_once("</script>").unwrap().0;
        let mut chars = script.char_indices();
        while let Some((start, quote)) = chars.next() {
            if !matches!(quote, '\'' | '"' | '`') { continue; }
            while let Some((end, c)) = chars.next() {
                if c == '\\' { chars.next(); continue; }
                if c == quote {
                    assert!(!has_colour(&script[start + 1..end]), "literal colour: {}", &script[start..=end]);
                    break;
                }
            }
        }
    }
}

#[test]
fn ui_dark_blocks_identical() {
    assert_eq!(block(":root[data-theme=dark]{"), block("@media (prefers-color-scheme:dark){:root:not([data-theme=light]){"));
}

fn themes() -> Vec<BTreeMap<&'static str, &'static str>> {
    let light = block(":root{");
    let mut dark = light.clone();
    dark.extend(block(":root[data-theme=dark]{"));
    vec![light, dark]
}

#[test]
fn ui_tokens_defined() {
    for theme in themes() {
        for usage in UI.split("var(").skip(1) {
            let name = usage.split(|c: char| c == ')' || c == ',' || c.is_whitespace()).next().unwrap();
            assert!(name == "--banner-stack-h" || theme.contains_key(name), "undefined {name}");
        }
    }
}

fn luminance(theme: &BTreeMap<&str, &str>, name: &str) -> f64 {
    let mut value = theme[name];
    for _ in 0..theme.len() {
        if let Some(alias) = value.strip_prefix("var(").and_then(|v| v.strip_suffix(')')) {
            value = theme[alias];
        } else { break; }
    }
    let hex = value.strip_prefix('#').expect("colour must resolve to hex");
    assert_eq!(hex.len(), 6);
    let channel = |i| {
        let c = u8::from_str_radix(&hex[i..i + 2], 16).unwrap() as f64 / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * channel(0) + 0.7152 * channel(2) + 0.0722 * channel(4)
}

#[test]
fn ui_token_contrast() {
    let mut pairs = vec![
        ("text", "bg", 4.5), ("text", "surface", 4.5),
        ("text-muted", "bg", 4.5), ("text-muted", "surface", 4.5), ("text-muted", "surface-sunken", 4.5),
        ("on-accent", "accent", 4.5), ("on-accent", "accent-hover", 4.5),
        ("link", "bg", 4.5), ("link", "surface", 4.5), ("link", "surface-sunken", 4.5),
        ("on-danger", "danger", 4.5), ("on-danger", "danger-hover", 4.5), ("danger-text", "surface", 4.5),
        ("success-text", "success-subtle", 4.5), ("warning-text", "warning-subtle", 4.5),
        ("danger-text", "danger-subtle", 4.5), ("info-text", "info-subtle", 4.5),
        ("neutral-text", "neutral-subtle", 4.5), ("accent-subtle-text", "accent-subtle", 4.5),
        ("violet-text", "violet-subtle", 4.5), ("teal-text", "teal-subtle", 4.5),
        ("toast-text", "toast-bg", 4.5), ("border-input", "surface", 3.0),
        ("focus", "bg", 3.0), ("focus", "surface", 3.0),
    ];
    for (i, theme) in themes().iter().enumerate() {
        if i == 1 { pairs.push(("accent", "surface", 3.0)); }
        for (fg, bg, threshold) in &pairs {
            let a = luminance(theme, &format!("--color-{fg}"));
            let b = luminance(theme, &format!("--color-{bg}"));
            let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
            assert!(ratio >= *threshold, "theme {i}: {fg} on {bg}: {ratio:.3} < {threshold}");
        }
        // Disabled text is informational, with no WCAG threshold.
        assert!(luminance(theme, "--color-text-disabled").is_finite());
    }
}

#[test]
fn gallery_contract_is_valid() {
    use crate::{backends, filestore, import_cli};
    use keelson_core::{changes, import};
    let contract = changes::parse_and_check(include_str!("../../../ui/fixtures/gallery.yaml"))
        .unwrap_or_else(|e| panic!("{e:?}"));
    struct Temp(std::path::PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
    }
    let dir = Temp(std::env::temp_dir().join(format!("keelson-ui-{}-{}", std::process::id(), keelson_core::new_id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let db = backends::open(dir.0.join("gallery.db").to_str().unwrap()).unwrap();
    keelson_core::ensure_tables(&db, &contract).unwrap();
    let files = filestore::LocalDir { dir: dir.0.join("files") };
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui/fixtures/files");
    let read = |rel: &str| import_cli::read_under(Some(&source), rel);
    let report = import::run(&db, &contract, Some(&files), &read,
        include_str!("../../../ui/fixtures/gallery.jsonl"), &import::Options::default())
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(report.records(), 264);
    assert_eq!(report.files, 1);
}

// Primitive checks complement the strict global colour, size and style checks.
#[test]
fn ui_primitives_use_tokens_and_no_inline_styles() {
    let css = UI.split_once("/* primitives:start").unwrap().1
        .split_once("/* primitives:end */").unwrap().0;
    for line in css.lines().filter(|line| !line.starts_with("@media")) {
        assert!(!line.contains("px"), "literal primitive size: {line}");
        for declaration in line.split(';') {
            if declaration.contains("transition:") || declaration.contains("animation:") {
                assert!(declaration.contains("var(--dur-") || declaration.contains("animation:none"),
                    "non-token motion: {declaration}");
            }
        }
    }
    let js = UI.split_once("// primitives:start").unwrap().1
        .split_once("// component-gallery:end").unwrap().0;
    for forbidden in ["style:", "style=", "cssText", "window.confirm", "window.alert", "window.prompt"] {
        assert!(!js.contains(forbidden), "primitive contains {forbidden}");
    }
    assert!(css.contains("@media (hover:hover)"));
    assert!(css.contains("@media (prefers-reduced-motion:reduce)"));
    assert!(css.contains("outline:var(--focus-w) solid var(--color-focus)"));
    assert!(css.contains("height:var(--control-h-md)"));
    assert!(css.contains("min-height:var(--tap)"));
}

#[test]
fn ui_component_gallery_is_opt_in() {
    assert!(UI.contains("if(n==='_gallery'&&ls.get('keelson.dev')==='1'){componentGallery();return}"));
    let pages = UI.split_once("const PAGES=").unwrap().1.split_once(';').unwrap().0;
    assert!(!pages.contains("_gallery"));
    let gallery = UI.split_once("function componentGallery(){").unwrap().1
        .split_once("// component-gallery:end").unwrap().0;
    for helper in ["iconButton", "button", "link", "chip", "counter", "input", "textarea",
        "select", "checkbox", "toggle", "fileInput", "field", "formError", "refPicker", "card",
        "banner", "toast", "empty", "skeleton", "dialog", "sheet", "menu", "table", "listItem",
        "pageHeader", "toolbar", "actionBar", "navItem", "navGroup", "segmented", "user", "pager", "loadMore"] {
        assert!(gallery.contains(&format!("ui.{helper}(")), "missing gallery example: {helper}");
    }
    assert!(!gallery.contains("api("), "the component gallery uses local fixtures");
}

#[test]
fn ui_no_inline_styles() {
    let script = UI.rsplit_once("<script>").unwrap().1;
    assert!(!UI.contains("style=\""));
    for line in script.lines() {
        let checked = line.replace(".style.setProperty('--", "custom-property(");
        if ["style:", ".style.", "cssText", "style=\"", "style='"]
            .iter().any(|pattern| checked.contains(pattern)) {
            panic!("inline style: {line}");
        }
    }
}

#[test]
fn ui_no_native_dialogs() {
    for call in ["confirm(", "alert(", "prompt("] {
        for (index, _) in UI.match_indices(call) {
            assert!(UI[..index].ends_with('.'), "native dialog: {call}");
        }
    }
    for call in ["window.confirm", "window.alert", "window.prompt"] {
        assert!(!UI.contains(call), "native dialog: {call}");
    }
}

#[test]
fn ui_overlay_navigation_and_layers() {
    assert!(UI.contains("history.replaceState(null,'',lastHash);if(leaving)return;if(!await leaveOk())return;dirty=false;location.hash=target"));
    assert!(UI.contains("aria-modal"));
    assert!(UI.contains("el.inert=top?el!==top.el"));
    assert!(UI.contains("e.key==='Tab'"));
    assert!(UI.contains("opener?.isConnected"));
    assert!(UI.contains("new ResizeObserver("));
    assert!(UI.contains(".style.setProperty('--banner-stack-h'"));
    assert_eq!(themes()[0]["--banner-stack-h"], "0px");
    assert!(UI.contains(".banner-stack:not(:empty){padding-bottom:env(safe-area-inset-bottom)}"));
    assert!(UI.contains(".action-bar{position:sticky;bottom:0;"));
    assert!(UI.contains("@media (max-width:768px){#main .action-bar{padding-bottom:calc(var(--space-3) + max(0px, env(safe-area-inset-bottom) - var(--banner-stack-h)))}}"));
    assert!(!UI.contains("bottom:var(--banner-stack-h)"));
    assert!(UI.contains("padding-bottom:calc(var(--space-6) + var(--banner-stack-h))"));
    assert!(UI.contains("padding-bottom:calc(var(--space-3) + var(--banner-stack-h))"));
    for legacy in ["function flash(", "function offline(", "function showUpdate(", "ov.onclick="] {
        assert!(!UI.contains(legacy), "unmigrated overlay: {legacy}");
    }
    let capture = include_str!("../../../ui/fixtures/capture.js");
    assert!(capture.contains("ui.appBanner("));
    assert!(capture.contains("ui.toast('Saved')"));
}

#[test]
fn ui_list_uses_components_and_keeps_typed_cells() {
    let list = UI.split_once("async function render(){").unwrap().1
        .split_once("function localDT(").unwrap().0;
    for helper in ["pageHeader", "toolbar", "table", "listItem", "empty", "pager",
        "loadMore", "skeleton", "chip", "toneFor", "field", "formError"] {
        assert!(list.contains(&format!("ui.{helper}(")), "missing list component: {helper}");
    }
    for forbidden in ["style:", ".style.", "tr.tabIndex", "tr.onkeydown", "className:'rc'", " ▲", " ▼"] {
        assert!(!list.contains(forbidden), "legacy list markup: {forbidden}");
    }
    let table = UI.split_once(" table({columns,").unwrap().1.split_once(" pageHeader(").unwrap().0;
    assert!(table.contains("'aria-sort'"));
    assert!(table.contains("'button','th-sort'"));
    assert!(table.contains("if(i===0&&onRowHref)"));
    assert!(table.contains("ui.link({href:onRowHref(r)"));
    assert!(table.contains("a.tabIndex=-1"));
    assert!(table.contains("if(!td.title)td.title=td.textContent"));
    assert!(!table.contains("row.tabIndex"));
    assert!(list.contains("cardsOnPhone:aud"));
    assert!(list.contains("list.append(ui.el('li','',ui.listItem("));
    assert!(list.contains("['number','money'].includes(f.type)"));
    let cell = UI.split_once("function cell(c,v)").unwrap().1.split_once("function fileLink(").unwrap().0;
    assert!(cell.contains("ui.chip({label:humanEnum(s),tone:ui.toneFor(cur,c,v)"));
    assert!(cell.contains("td.title=new Date(v).toLocaleString()"));
}

#[test]
fn ui_record_preserves_read_layout_and_contract_sections() {
    let record = UI.split_once("async function form(").unwrap().1
        .split_once("function askInputs(").unwrap().0;
    for contract in ["ui.el('dl','read-list')", "ui.el('dt','read-label'",
        "ui.el('dd','read-value')", "read-item-full", "v.includes('\\n')||v.length>60",
        "open:!section.folded", "if(modal&&count>6)fm.classList.add('wide')",
        "tone:ui.toneFor(ent,lc.field,st)", "humanEnum(String(st))"] {
        assert!(record.contains(contract), "missing record contract: {contract}");
    }
    assert!(record.find("'Worked out'").unwrap() < record.find("for(const section of sections)").unwrap());
    assert!(UI.contains("minmax(min(100%,var(--measure-read)),1fr)"));
    assert!(UI.contains(".read-item-full{grid-column:1/-1}"));
    for helper in ["pageHeader", "banner", "field", "actionBar", "formError", "busy"] {
        assert!(record.contains(&format!("ui.{helper}(")), "missing record helper: {helper}");
    }
    assert!(record.contains("NEG.test(t.title||t.name||'')?'danger-secondary'"));
    assert!(record.contains("fm.append(g,acts,xb)"));
    assert!(record.contains("actions:[acts],form:fm"));
}

#[test]
fn ui_record_inputs_and_lines_use_components() {
    let fields = UI.split_once("function fieldInput(").unwrap().1
        .split_once("// What the form sends").unwrap().0;
    for helper in ["select", "refPicker", "checkbox", "input", "textarea"] {
        assert!(fields.contains(&format!("ui.{helper}(")), "missing input helper: {helper}");
    }
    for rule in ["f.max>200", "String(val).includes('\\n')", "String(val).length>80", "instructions?|terms"] {
        assert!(fields.contains(rule), "missing long-text rule: {rule}");
    }
    assert!(UI.contains("readValue(f,picker||i,rec)"), "save the chosen ID, not the search label");
    assert!(UI.contains("ks.files.filter(x=>x instanceof File)"), "upload dropped files too");
    assert!(UI.contains("copy.type='button'"), "phone Save must not also submit its clone");
    assert!(UI.contains(".action-bar-more>.btn,.action-bar-more>.menu-wrap{flex:1 1 0;min-width:0}"));
    let lines = UI.split_once("async function linesBox(").unwrap().1
        .split_once("async function gallery()").unwrap().0;
    for helper in ["card", "table", "listItem", "empty"] {
        assert!(lines.contains(&format!("ui.{helper}(")), "missing lines helper: {helper}");
    }
    assert!(lines.contains("num:['number','money'].includes(fdef(L,key)?.type)"));
    assert!(!lines.contains(".style."));
    assert!(!lines.contains("tr.tabIndex"));
    let related = UI.split_once("async function explain(").unwrap().1
        .split_once("// The document viewer:").unwrap().0;
    assert!(related.contains("fmt(k,c.result,ent)"));
    for helper in ["card", "banner", "link"] {
        assert!(related.contains(&format!("ui.{helper}(")));
    }
}

#[test]
fn ui_no_unicode_icons() {
    for c in ['☰', '«', '»', '⌕', '▾', '▸', '▲', '▼', '›', '×'] {
        let forms = [c.to_string(), format!("\\u{:04x}", c as u32),
            format!("\\u{{{:x}}}", c as u32), format!("\\{:x}", c as u32),
            format!("&#{};", c as u32), format!("&#x{:x};", c as u32)];
        for line in UI.lines() {
            // Quantity prose may use multiplication or a separator, never an icon.
            if c == '×' && line == r#" if(sp.pair)vs.push(f(sp.pair[0])+' \u00d7 '+f(sp.pair[1]));"# { continue; }
            for form in &forms {
                assert!(!line.to_lowercase().contains(form), "Unicode icon {form}: {line}");
            }
        }
    }
}

#[test]
fn ui_navigation_uses_components_and_keeps_state() {
    let nav = UI.split_once("function head(t)").unwrap().1
        .split_once("// Lists come one page").unwrap().0;
    for helper in ["iconButton", "segmented", "user", "navItem", "navGroup"] {
        assert!(nav.contains(&format!("ui.{helper}(")), "missing navigation helper: {helper}");
    }
    assert!(!nav.contains("ttl.textContent"));
    for state in ["keelson.menu", "keelson.fold", "meta.menu", "holds(x.items)", "can('owner')", "inbox.can"] {
        assert!(nav.contains(state), "lost navigation state: {state}");
    }
    assert!(UI.contains("items.hidden=!open"));
    assert!(UI.contains("onChange?.(open)"));
    assert!(UI.contains("html.rail .nav-group-items[hidden]{display:block!important}"));
    assert!(UI.contains(".nav-group .nav-group{margin-left:var(--space-4)}"));
    assert!(UI.contains(".nav-item[aria-current=page]{background:var(--color-selected)"));
    assert!(UI.contains("box-shadow:inset var(--bar-w) 0 0 var(--color-accent)"));
    assert!(UI.contains("top:calc(-1*var(--space-1));right:calc(-1*var(--space-1))"));
}

#[test]
fn ui_navigation_topbar_focus_and_counters() {
    assert!(UI.contains("[['burger','menu','Menu'],['find','search','Search'],['bell','bell','Notifications']]"));
    assert!(UI.contains("const b=ui.iconButton({icon,label});b.id=id"));
    assert!(UI.contains("#top.big #ttl{opacity:0}"));
    assert!(UI.contains("top.classList.toggle('big',e.isIntersecting)"));
    assert!(UI.contains("if(e.key==='Escape')closeMenu()"));
    let close = UI.split_once("const closeMenu=").unwrap().1.split_once('\n').unwrap().0;
    assert!(close.contains("document.body.classList.contains('open')"));
    assert!(close.contains("document.getElementById('burger').focus()"));
    for marker in ["function paintCount()", "function paintInbox()"] {
        let paint = UI.split_once(marker).unwrap().1.split_once('\n').unwrap().0;
        assert!(paint.contains("querySelector('.counter')?.set("));
        assert!(paint.contains("setAttribute('aria-label'"));
    }
}

#[test]
fn ui_inbox_labels_money_and_decisions() {
    let inbox = UI.split_once("async function approvalsPage(again,quiet)").unwrap().1
        .split_once("// Search and go to").unwrap().0;
    // an item of a kind the open screen does not know: read the contract again, never leave the page blank
    assert!(inbox.contains("if(!again&&j.items.some(it=>!meta.entities[it.entity])){await reloadMeta();"));
    assert!(!inbox.contains("if(!E)continue;"), "an unknown kind is shown with a Refresh, not skipped");
    for required in ["ui.card(", "ui.counter(j.count)", "ui.el('dl','meta-list')",
        "ui.el('dt','',ftitle(it.entity,k))", "ui.el('dd','',value)",
        "fmt(k,v,it.entity)", "humanEnum(String(it.state))", "ui.toneFor(it.entity,E.lifecycle?.field,it.state)",
        "\n  for(const[k,v]of Object.entries(it.summary||{})){if(E.sends&&k==='created_at')continue;",
        "E.sends&&!sub.children.length?null:sub", "if(!E.sends)for(const d of it.decisions)",
        "!primaryUsed", "negative?'danger-secondary'", "ui.formError(errors)"] {
        assert!(inbox.contains(required), "missing inbox contract: {required}");
    }
    assert!(UI.contains("(Object.is(v,-0)?0:v).toLocaleString"));
    assert!(UI.contains("f.type==='money'&&typeof v==='number')return money(v)"));
}

#[test]
fn ui_offers_a_refresh_when_a_newer_screen_or_contract_is_live() {
    // The page compares its build and contract with the live answer.
    assert!(UI.contains("<meta name=\"keelson-build\" content=\"__BUILD__\">"));
    let live = UI.split_once("function liveAnswer(w,prev)").unwrap().1.split_once("async function startLive()").unwrap().0;
    assert!(live.contains("unread=w.unread;paintCount()") && live.contains("ui.appBanner('update-bar',updateBanner())"));
    assert!(UI.contains("w.build!==BUILD") && UI.contains("w.contract_version!==me.contract_version"));
    assert!(live.contains("if(newBuild)checkServiceWorker(w.build)"));
    let visibility = UI.split_once("function liveVisibility()").unwrap().1.split_once("for(const type of").unwrap().0;
    assert!(visibility.contains("checkServiceWorker();") && UI.contains("navigator.serviceWorker?.getRegistration();await r?.update()"));
    // Refresh drops the kept copy of the page first, or the service worker would answer with the old one
    assert!(UI.contains("if(k.startsWith('keelson-shell-'))await (await caches.open(k)).delete('/')"));
    // the menu's foot names the contract version; applying or rolling back a change reads it again
    assert!(UI.contains("side.append(foot(me.version,me.contract_version))"));
    assert!(!UI.contains("meta=await api('GET','/meta');show("), "after a change, me is read again too");
}

#[test]
fn ui_live_checks_resume_quietly_and_keep_open_page_state() {
    let live = UI.split_once("// live-helpers:start").unwrap().1.split_once("// live-helpers:end").unwrap().0;
    for part in ["locks.request('keelson-live:'+person", "new Source('/api/v1/live/stream'",
        "stream.addEventListener('live'", "stream.addEventListener('end'", "s.source?.close()",
        "livePollDelay", "liveDelay", "liveSequence"] {
        assert!(live.contains(part), "missing live behavior: {part}");
    }
    let quiet = UI.split_once("async function quietGet(").unwrap().1.split_once("function liveScreen(").unwrap().0;
    assert!(quiet.contains("redirect:'manual'") && quiet.contains("r.status===401"));
    assert!(!quiet.contains("await api(") && !quiet.contains("gateSignIn()"));
    assert!(UI.contains("await startLive();") && UI.contains("keepView(main,body)") &&
        UI.contains("This record was changed by someone else") && UI.contains("This record has new information"));
    assert!(UI.contains("locked=true;ui.appBanner('live-signin',null)"));
    assert!(UI.contains("if(locked)return;\n ui.appBanner('live-signin',"));
    let related = UI.split_once("function relatedSections(").unwrap().1
        .split_once("function queuedEmailNotice(").unwrap().0;
    assert!(related.contains("merge=j=>{for(const[e,m]of Object.entries(j._labels||{}))"));
    assert!(related.contains("merge(j);\n  probes?.push({url:path,data:j,active:()=>el.isConnected});"));
    assert!(related.contains("probes?.push({url,data:j,active:()=>ul.isConnected});"));
    let test = include_str!("../../../ui/live.test.cjs");
    assert!(test.contains("// live-helpers:start") && test.contains("vm.runInContext"));
}

#[test]
fn ui_notifications_unread_and_push_toggle() {
    let notices = UI.split_once("async function notificationsPage()").unwrap().1
        .split_once("// The approval inbox").unwrap().0;
    for required in ["ui.pageHeader(", "ui.card({flush:true,body:[list,none,more]})", "'notice-item'",
        "if(!n.read_at)", "it.dataset.unread=''", "'field-label is-sr','Unread'", "ui.empty(",
        "'/notifications/read-all'", "'/notifications/clear-read'", "encodeURIComponent(id)+'/'+how", "openUrl(n.url)",
        "group=1&limit='+limit", "'unread=1':'read=1'", "label:'Clear read'", "'Show earlier'", "n.read_at?'clear':'read'",
        "ui.iconButton({icon:'close'", "swipeAside(it,dismiss)"] {
        assert!(notices.contains(required), "missing notification contract: {required}");
    }
    assert!(UI.contains(".notice-item[data-unread]::before"));
    assert!(UI.contains("@media (hover:hover){.notice-item:hover"));
    let push = UI.split_once("async function pushBox()").unwrap().1
        .split_once("async function notificationsPage()").unwrap().0;
    for required in ["ui.card(", "ui.toggle(", "checked:!!sub", "ui.formError(errors)",
        "Notification.requestPermission()", "sub.unsubscribe()", "sub.toJSON()",
        "ui.banner({tone:'warning'", "Pop-ups are not on for this device", "label:'Turn on'",
        "site settings icon beside the address bar", "select Allow, then reload"] {
        assert!(push.contains(required), "missing push contract: {required}");
    }
}

#[test]
fn ui_palette_header_listbox_and_footer() {
    let palette = UI.split_once("function palette()").unwrap().1
        .split_once("document.addEventListener('keydown'").unwrap().0;
    for required in ["ui.input({type:'text'", "role:'listbox'", "body:ul,actions:[hint],size:'md'",
        "querySelector('.dialog-header').append(ui.field(", "initialFocus:inp",
        "aria-activedescendant", "aria-expanded", "aria-selected", "ArrowDown", "ArrowUp",
        "await leaveOk()", "seq++;clearTimeout(tm)"] {
        assert!(palette.contains(required), "missing palette contract: {required}");
    }
    assert!(!palette.contains("label:'Close'"));
    assert!(UI.contains("padding-top:10vh"));
    assert!(UI.contains("width:min(var(--measure-palette)"));
    assert!(!UI.contains("#pal input{"));
}

#[test]
fn ui_admin_tables_and_key_disclosure() {
    let settings = UI.split_once("async function settingsPage()").unwrap().1
        .split_once("function connectPage()").unwrap().0;
    for required in ["ui.field(", "ui.toggle(", "ui.prompt(", "ui.busy(",
        "['Name','Access','Roles','Actions']", "['Name','Access','Actions']",
        "cardsOnPhone:true", "$('details',{className:'read-section'})", "'Cannot see: '",
        "kn.value=''", "tone:'warning',title:'Copy this key now',text:'It is not shown again.'",
        "navigator.clipboard.writeText(k.key)", "u.name===me.actor?'':rm",
        "if(!can('owner'))", "if(me.is_user)"] {
        assert!(settings.contains(required), "missing admin behavior: {required}");
    }
    let build = UI.split_once("function reportBox(").unwrap().1
        .split_once("// Each render owns its polls").unwrap().0;
    assert!(build.contains("rows:versionRows"));
    assert!(build.contains("cardsOnPhone:true"));
    assert!(build.contains("ui.textarea({value:c.contract,code:true})"));
    assert!(build.contains("label:'Approve and apply',kind:'secondary'"));
    let assets = UI.split_once("async function assetsPage()").unwrap().1
        .split_once("let people=null;").unwrap().0;
    for required in ["cardsOnPhone:true", "ui.fileInput(", "ui.field(",
        "can('owner')&&a.declared", "a.use!=='documents'", "tone:'warning',icon:'alert'",
        "'/restore'", "method:'PUT'"] {
        assert!(assets.contains(required), "missing assets behavior: {required}");
    }
    assert!(!assets.contains("kind:'primary'"));
}

#[test]
fn ui_admin_auth_and_remote_keep_guards() {
    let auth = UI.split_once("function field(fm,label,props)").unwrap().1
        .split_once("let locked=false").unwrap().0;
    for required in ["ui.field({label,control:i,required:props.required})", "ui.card(",
        "dismissible:false,layer:'signin'", "side.hidden=true", "side.hidden=sideHidden",
        "p.value!==p2.value", "setup_code:c?c.value:undefined", "autocomplete:'current-password'",
        "minLength:10", "ui.busy(submit", "src:'/assets/icon.png?v=2'"] {
        assert!(auth.contains(required), "missing auth behavior: {required}");
    }
    let remote = UI.split_once("async function remotePage()").unwrap().1
        .split_once("async function settingsPage()").unwrap().0;
    for required in ["cur==='Remote'&&page.isConnected", "if(!s.can_change)",
        "token=ui.input({type:'password',autocomplete:'new-password'})",
        "finally{token.value='';body.token=''}", "if(!active())return",
        "tone:v.healthy?'success':v.running&&!v.connected?'info':'danger'",
        "ui.field({label,control})", "ui.busy(b,"] {
        assert!(remote.contains(required), "missing remote behavior: {required}");
    }
}

// Small lexical checks for this single-file UI; no regex or browser dependency.
// Keep strings intact so prose, query selectors and comments cannot count as
// class assignments. Punctuation stays separate for balanced argument scanning.
fn js_tokens(source: &str) -> Vec<&str> {
    let mut result = Vec::new();
    let mut i = 0;
    let bytes = source.as_bytes();
    while i < bytes.len() {
        let start = i;
        match bytes[i] {
            b if b.is_ascii_whitespace() => { i += 1; continue; }
            b'/' if source[i..].starts_with("//") => {
                i += source[i..].find('\n').unwrap_or(source.len() - i); continue;
            }
            b'/' if source[i..].starts_with("/*") => {
                i += source[i..].find("*/").expect("closed comment") + 2; continue;
            }
            quote @ (b'\'' | b'"' | b'`') => {
                i += 1;
                while i < bytes.len() && bytes[i] != quote {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                i += 1;
            }
            b if b.is_ascii_alphabetic() || b == b'_' || b == b'$' => {
                i += 1;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'$')) { i += 1; }
            }
            _ => { i += source[i..].chars().next().unwrap().len_utf8(); }
        }
        result.push(&source[start..i]);
    }
    result
}

fn expression_end(ts: &[&str], start: usize) -> usize {
    let mut depth = 0;
    for (i, t) in ts.iter().enumerate().skip(start) {
        if depth == 0 && matches!(*t, "," | ";" | ")" | "}") { return i; }
        match *t {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => depth -= 1,
            _ => {}
        }
    }
    ts.len()
}

fn class_words(expression: &[&str], classes: &mut std::collections::BTreeSet<String>) {
    for (i, t) in expression.iter().enumerate() {
        if !t.starts_with(['\'', '"', '`']) { continue; }
        // A string compared in a ternary's condition is a value, not a class.
        if expression.get(i + 1) == Some(&"?") || expression.get(i + 1) == Some(&"=") { continue; }
        for word in t[1..t.len() - 1].split_whitespace() {
            if word.ends_with('-') {
                // Finite public helper variants (section 3); never infer a used
                // variant from CSS, which would let dead selectors pass.
                let suffixes: &[&str] = match word {
                    "btn-" => &["primary", "secondary", "ghost", "danger", "danger-secondary", "md", "sm"],
                    "icon-" | "dialog-" => &["sm", "md", "lg"],
                    "avatar-" => &["sm", "md"],
                    "chip-" => &["neutral", "info", "success", "warning", "danger", "accent", "violet", "teal"],
                    "banner-" => &["neutral", "info", "success", "warning", "danger", "accent", "neutral-inverse"],
                    "toast-" => &["info", "danger"],
                    "skeleton-" => &["rows", "cards", "record"],
                    "sheet-" => &["header", "body", "footer"],
                    _ => panic!("unhandled dynamic class prefix: {word}"),
                };
                classes.extend(suffixes.iter().map(|s| format!("{word}{s}")));
            } else {
                assert!(word.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')), "unhandled class expression: {t}");
                classes.insert(word.to_string());
            }
        }
    }
}

fn assigned_classes(script: &str) -> std::collections::BTreeSet<String> {
    let ts = js_tokens(script);
    let mut classes = std::collections::BTreeSet::new();
    for i in 0..ts.len() {
        let mut start = None;
        if (ts[i] == "className" && matches!(ts.get(i + 1), Some(&":" | &"=")) && ts.get(i + 2) != Some(&"="))
            || (ts[i] == "class" && ts.get(i + 1) == Some(&":")) { start = Some(i + 2); }
        if ts.get(i..i + 4) == Some(&["ui", ".", "el", "("]) {
            start = Some(expression_end(&ts, i + 4) + 1);
        }
        if ts[i] == "classList" && ts.get(i + 1) == Some(&".") && matches!(ts.get(i + 2), Some(&"add" | &"remove" | &"toggle")) {
            let mut arg = i + 4;
            loop {
                let end = expression_end(&ts, arg);
                class_words(&ts[arg..end], &mut classes);
                if ts[i + 2] == "toggle" || ts.get(end) != Some(&",") { break; }
                arg = end + 1;
            }
        }
        if let Some(start) = start {
            class_words(&ts[start..expression_end(&ts, start)], &mut classes);
        }
    }
    classes
}

fn css_classes(css: &str) -> std::collections::BTreeSet<String> {
    let mut classes = std::collections::BTreeSet::new();
    // Only inspect selector preludes, not declarations (decimal sizes, URLs).
    let mut prelude = String::new();
    let mut rest = css;
    while !rest.is_empty() {
        if rest.starts_with("/*") {
            rest = &rest[rest.find("*/").expect("closed CSS comment") + 2..]; continue;
        }
        let c = rest.chars().next().unwrap();
        rest = &rest[c.len_utf8()..];
        if c == '{' {
            if !prelude.trim_start().starts_with('@') {
                for part in prelude.split('.').skip(1) {
                    let name: String = part.chars().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).collect();
                    if name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') { classes.insert(name); }
                }
            }
            prelude.clear();
        } else if matches!(c, '}' | ';') { prelude.clear(); }
        else { prelude.push(c); }
    }
    classes
}

#[test]
fn ui_classes_exist() {
    let css = UI.split_once("<style>").unwrap().1.split_once("</style>").unwrap().0;
    let selectors = css_classes(css);
    let mut assigned = std::collections::BTreeSet::new();
    for script in UI.split("<script").skip(1) {
        assigned.extend(assigned_classes(script.split_once('>').unwrap().1.split_once("</script>").unwrap().0));
    }
    // Static HTML class attributes, if introduced, must also have styles.
    let markup = UI.split("<script").map(|s| s.rsplit_once("</script>").map_or(s, |(_, rest)| rest)).collect::<String>();
    for quote in ['"', '\''] {
        for value in markup.split(&format!("class={quote}")).skip(1) {
            assigned.extend(value.split(quote).next().unwrap().split_whitespace().map(str::to_owned));
        }
    }
    let missing: Vec<_> = assigned.difference(&selectors).collect();
    let unused: Vec<_> = selectors.difference(&assigned).collect();
    assert!(missing.is_empty() && unused.is_empty(), "missing selectors: {missing:?}; unused selectors: {unused:?}");
}

#[test]
fn ui_class_check_reads_assignments_not_prose_or_queries() {
    let used = assigned_classes("// className:'comment'\nconst text='prose';ui.el('div',ok?'field is-sr':'field');e.classList.add('one','two');e.classList.toggle('open',true);e.querySelector('.dead');e.className='chip chip-'+tone;");
    for name in ["field", "is-sr", "one", "two", "open", "chip-warning"] { assert!(used.contains(name)); }
    for name in ["comment", "prose", "dead"] { assert!(!used.contains(name)); }
    assert_eq!(css_classes("/* .comment{} */ @media(max-width:768px){.live:not(.state){opacity:.5}}"), ["live".to_string(), "state".to_string()].into());
}

#[test]
fn ui_no_literal_sizes() {
    let outside = format!("{}{}", UI.split_once("/* tokens:start").unwrap().0, UI.split_once("/* tokens:end */").unwrap().1);
    // Media queries are the sole breakpoint exception, in CSS and matchMedia.
    let mut checked = String::new();
    let mut rest = outside.as_str();
    while let Some(i) = [rest.find("(max-width:"), rest.find("(min-width:")].into_iter().flatten().min() {
        checked.push_str(&rest[..i]);
        rest = &rest[i..];
        rest = &rest[rest.find(')').unwrap() + 1..];
    }
    checked.push_str(rest);
    for (i, c) in checked.char_indices() {
        if !c.is_ascii_digit() { continue; }
        let suffix = &checked[i..];
        let n = suffix.bytes().take_while(u8::is_ascii_digit).count();
        if suffix[n..].starts_with("px") {
            assert!(matches!(&suffix[..n], "0" | "1"), "literal size: {}", &suffix[..n + 2]);
        }
    }
    let css = checked.split_once("<style>").unwrap().1.split_once("</style>").unwrap().0;
    for rule in css.split(['{', '}', ';']) {
        let Some((property, value)) = rule.trim().split_once(':') else { continue; };
        if property == "z-index" { assert!(value == "1" || (value.starts_with("var(--z-") && value.ends_with(')')), "literal layer: {rule}"); }
        if property.starts_with("transition") || property.starts_with("animation") {
            for (i, c) in value.char_indices() {
                if c.is_ascii_digit() {
                    let suffix = &value[i..];
                    let n = suffix.bytes().take_while(|b| b.is_ascii_digit() || *b == b'.').count();
                    assert!(!suffix[n..].starts_with('s') && !suffix[n..].starts_with("ms"), "literal motion: {rule}");
                }
            }
        }
    }
}

#[test]
fn ui_changes_page_pages_and_loads_reports_on_open() {
    let pages = UI.split_once("const PAGES=").unwrap().1.split_once(';').unwrap().0;
    assert!(pages.contains("Changes:()=>changesPage()"));
    let page = UI.split_once("async function changesPage(){").unwrap().1.split_once("function contractRead(yaml){").unwrap().0;
    for part in ["LIM=25", "'/changes?limit='+LIM+'&offset='+offset", "my!==seq||!active()", "Math.ceil(j.total/LIM)-1",
        "if(j.total>LIM)host.append(ui.pager(", "pageSize:LIM", "host.focus({preventScroll:true})", "host.scrollIntoView({block:'start'})",
        "ui.card(", "ui.el('details','read-section'", "'Show details'", "details.open=previous?.details.open??proposed", "details.ontoggle=async",
        "if(!details.open||loading||loaded", "ui.skeleton()", "encodeURIComponent(c.id)",
        "reportBox(report)", "t.passed===false", "t.failures", "ui.formError(content).set", "loaded=true",
        "c.updating?updatingHint()", "c.status==='stale'&&c.note", "'Out of date: '+c.note",
        "if(report?.rebased)", "'Updated for contract v'+fresh.base_version",
        "if(fresh.updating&&!c.updating){content.prepend(updatingHint());void load(st.off,false,true)}",
        "if(['change_updated','change_updating'].includes(e.err?.code))await load(st.off,false,true)",
        "old?.key===JSON.stringify(c)?old:card(c,old)", "if(!quiet)er.replaceChildren()", "clearTimeout(timer)",
        "[...shown.values()].some(c=>c.updating))timer=setTimeout(()=>{if(active())void load(st.off,false,true)},5000)"] {
        assert!(page.contains(part), "the changes page lacks: {part}");
    }
    let report = page.split_once("const fresh=await api('GET',path+'?contract=0')").unwrap().1;
    let actions = report.split_once("if(fresh.status==='proposed'&&can('owner')){").unwrap().1;
    let (reject, approve) = actions.split_once("if(report&&!c.updating&&!fresh.updating){").unwrap();
    assert!(reject.contains("act('reject',{})"));
    assert!(approve.contains("act('approve',{base_version:fresh.base_version})"));
    assert!(!page.contains("innerHTML"), "report and test text must be rendered as text");
    assert!(UI.contains("section('Pager with page number',ui.pager("));
}

#[test]
fn ui_contract_page_reads_as_folding_coloured_parts_with_a_search() {
    let page = UI.split_once("function contractRead(yaml){").unwrap().1.split_once("function bytes(n)").unwrap().0;
    for part in ["ui.el('pre','code-view'", "ui.el('span','code-line'", "ui.el('span','tok-ln'", "ui.el('span','tok-key'", "ui.el('span','tok-str'",
        "ui.el('span','tok-num'", "ui.el('span','tok-com'", "$('mark',0,", "className:'read-section'", "type:'search'", "blankLabel:'Jump to…'",
        "label:'Open all'", "label:'Close all'", "options:[['read','Read'],['edit','Edit']]", "contractRead(ta.value)", "ui.textarea({value:c.contract,code:true})",
        "'/changes/validate'", "api('POST','/changes'"] {
        assert!(page.contains(part), "the contract page lacks: {part}");
    }
    assert!(!page.contains("innerHTML"), "the contract's text is never set as HTML");
}

#[test]
fn ui_connectors_page_follows_the_backups_pattern() {
    let pages = UI.split_once("const PAGES=").unwrap().1.split_once(';').unwrap().0;
    assert!(pages.contains("Connectors:()=>connectorsPage()"));
    // the menu item, like Backups, is for build scope and up
    let nav = UI.split_once("function head(t)").unwrap().1.split_once("// Lists come one page").unwrap().0;
    assert!(nav.contains("if(can('owner')||(can('build')&&connectorEntities().length))item('Connectors',b)"));
    assert!(nav.contains("cur==='Connectors'"), "the Account group opens on the page");
    assert!(UI.contains("const connectorEntities=()=>Object.keys(meta.entities).filter(n=>meta.entities[n].source||meta.entities[n].sends)"));
    let page = UI.split_once("async function connectorsPage(){").unwrap().1.split_once("async function remotePage(){").unwrap().0;
    // the form and buttons are the owner's; status is for everyone who may open the page
    assert!(page.contains("if(!can('owner'))"));
    for call in ["api('GET','/connectors')", "path+'/settings',b)", "path+'/check',{}", "path+'/sync',{}", "path+'/connect'", "path+'/disconnect'", "path+'/mailboxes'", "path+'/mailboxes?verify='"] {
        assert!(page.contains(call), "missing REST call: {call}");
    }
    // sign-in leads: Connect, the code shown large with a copy button and Microsoft's address, updating by itself
    let signin = page.find("Sign in with Microsoft").unwrap();
    assert!(signin < page.find("Advanced: connect with an app registration").unwrap(), "sign-in comes first; the app registration is under Advanced");
    assert!(page.contains("label:'Sign in with Microsoft',kind:'primary'") && page.contains("'signin-code',r.user_code") && page.contains("navigator.clipboard.writeText(r.user_code)"));
    assert!(page.contains("ui.link({href:r.verification_uri") && page.contains("This page updates by itself"));
    assert!(page.contains("'Connected as '") && page.contains("label:'Disconnect'") && page.contains("kindLabel"));
    assert!(page.contains("An administrator must sign in once") && page.contains("signIn(true,adminBtn)"), "a group: the administrator sign-in, offered");
    assert!(page.contains("Shared mailboxes cannot be listed by Microsoft; type the address."));
    assert!(page.contains("Sign-in client ID") && page.contains("signin_client_id"), "the operator's own client id, under Advanced");
    assert!(UI.contains(".signin-code{"), "the code is large");
    // a saved secret is never shown, and a blank one is not sent (the server keeps the saved one)
    assert!(page.contains("type:'password'") && page.contains("if(inputs.client_secret.value)b.client_secret="));
    assert!(page.contains("Leave blank to keep the saved secret"));
    assert!(page.contains("Mail older than the start date is never read. Nothing syncs until a start date is set."));
    // each part is its own card; a missing app ID is asked for in place; errors show inside the card
    assert!(page.contains("part('Connection',signinBox,boxes),part('Schedule',schedule),part('Advanced',adv)"));
    assert!(page.contains("c0.signin_ready===false") && page.contains("label:'Save app ID',kind:'primary'"));
    assert!(page.contains("ui.el('dl','meta-list')") && page.contains("er.append(ui.banner({tone:'danger',text:say(e.message)}))"));
    for step in ["Microsoft Entra", "Mail.Read", "Grant admin consent", "RBAC for Applications", "New-ApplicationAccessPolicy", "client secret"] {
        assert!(page.contains(step), "setup guide lacks: {step}");
    }
    assert!(page.contains("className:'read-section'") && !page.contains("open:"), "the guide is folded");
    assert!(!page.contains("style=\""), "no inline styles");
}

#[test]
fn ui_send_only_signin_outage_has_one_danger_banner_for_all_readers() {
    let page = UI.split_once("async function connectorsPage(){").unwrap().1.split_once("async function remotePage(){").unwrap().0;
    let send_only = page.split_once("if(sendOnly){").unwrap().1.split_once("const ready=").unwrap().0;
    assert_eq!(send_only.matches("ui.banner({tone:'danger',title:'Sign in again'").count(), 1);
    assert!(send_only.contains("ui.banner({tone:'danger',title:'Sign in again',text:say(c.reason)})"));
    assert!(send_only.contains("label:c.reconnect_needed?'Sign in again'") && send_only.contains("tone:c.reconnect_needed?'danger'"));
    assert!(page.find("paint(c0)").unwrap() < page.find("if(!can('owner'))").unwrap());
    assert!(page.contains("if(c0.reconnect_needed&&!sendOnly)"));
}

#[test]
fn ui_background_jobs_banner_card_and_record_notice_use_their_scoped_status() {
    assert!(UI.find("id=\"jobs-banner\"").unwrap() < UI.find("id=\"top\"").unwrap());
    let jobs = UI.split_once("function paintJobs(jobs){").unwrap().1.split_once("function emailLog").unwrap().0;
    for part in ["can('owner')&&jobs?.state==='stalled'", "if(!can('owner'))", "quietGet('/connectors/jobs')",
        "title:'Background jobs'", "cardsOnPhone:true", "api('POST','/connectors/jobs/restart',{})"] {
        assert!(jobs.contains(part), "missing {part}");
    }
    let record = UI.split_once("function queuedEmailNotice").unwrap().1.split_once("// The fields a move asks for").unwrap().0;
    for part in ["Waiting · sending stalled", "r.$sending?.stalled_since", "r.$sending.queued_at", "tone:'warning'",
        "can('owner')?['Tell an admin or see '", "if(E.sends&&chip",
        "if(stageChanged&&!editing&&!dirty&&!overlays.length)", "await openRecord(ent,rec.id,true)"] {
        assert!(record.contains(part), "missing {part}");
    }
    assert!(UI.contains("if(screen?.queuedEmail)screen.work.request()"));
    for private in ["last_error", "disk_free_bytes", "queue.waiting", "OutgoingMail"] { assert!(!record.contains(private)); }
}

#[test]
fn ui_audit_log_list_is_drawn_after_it_loads() {
    // show() skips drawing a list the person has left, and one for an unknown entity;
    // the Audit log is a list that is not an entity, so that check must let it through
    // (it once stayed on the loading skeleton for good)
    let show = UI.split_once("async function show(n,q)").unwrap().1.split_once("// One record on its own page").unwrap().0;
    assert!(show.contains("if(!p.active()||(n!=='Audit'&&!meta.entities[n]))return;\n render()}"));
    assert!(!show.contains("if(cur!==n||!meta.entities[n])return;"), "Audit is never stopped by the entity check");
}

#[test]
fn ui_tests_page_has_three_cards_and_uses_the_test_routes() {
    let pages = UI.split_once("const PAGES=").unwrap().1.split_once(';').unwrap().0;
    assert!(pages.contains("Tests:()=>testsPage()"));
    // in the Build group beside Changes and Contract, for build scope and up; the group opens on the page
    let nav = UI.split_once("function head(t)").unwrap().1.split_once("// Lists come one page").unwrap().0;
    assert!(nav.contains("if(can('build')){item('Changes',b);item('Contract',b);item('Tests',b);if(hasAutos)item('Automations',b)}"));
    assert!(nav.contains("['Changes','Contract','Tests','Automations','Assets','Connect','Audit'].includes(cur)"));
    let page = UI.split_once("// Build > Tests: a case, and the trace of a dry run").unwrap().1.split_once("// Settings > Connectors:").unwrap().0;
    // each topic is its own card; making a case and trying a rule are the owner's
    for card in ["ui.card({title:'Test cases'})", "ui.card({title:'New test case'})", "ui.card({title:'Try a rule'})"] {
        assert!(page.contains(card), "missing card: {card}");
    }
    assert!(page.contains("if(can('owner'))page.append(testsNewCard(ctx),testsTryCard(ctx))"));
    assert!(page.contains("owner=can('owner')") && page.contains("if(owner)acts.push(ui.menu({trigger:ui.iconButton({icon:'more'") && page.contains("{label:'Edit',onClick:()=>ctx.edit(c)},{label:'Delete',danger:true"), "Edit and Delete are the owner's, in the row's More menu");
    for call in ["api('GET','/tests')", "api('GET','/automations')", "api('POST',path,{})", "'/tests/run'", "'/tests/'+encodeURIComponent(c.name)+'/run'", "api('DELETE','/tests/'+encodeURIComponent(c.name))",
        "api('POST','/tests/run',{case:one()})", "api('PUT','/tests/'+encodeURIComponent(c.name),{case:c})", "'/automations/'+encodeURIComponent(a.name)+'/try'", "'/try/case'", "api('PUT','/tests/'+encodeURIComponent(n),{case:{...d.case,name:n}})"] {
        assert!(page.contains(call), "missing REST call: {call}");
    }
    // the list: one compact row per case (a details whose summary is a list item), a chip for the last result, Run on each row
    // and Run all, a count, a search by name, All / Failed / Passed, 25 rows at a time, and a confirmed delete
    assert!(page.contains("ui.el('ul','list test-list'") && page.contains("$('details',{className:'test-row'})") && page.contains("ui.el('summary','list-item'"));
    assert!(page.contains("label:'Run all'") && page.contains("label:'Run',size:'sm'"));
    assert!(page.contains("{passed:'Passed',failed:'Failed',none:'Not run'}") && page.contains("' passed, '") && page.contains("' failed'"));
    assert!(page.contains("options:[['all','All'],['failed','Failed'],['passed','Passed']]") && page.contains("type:'search'") && page.contains("PAGE=25") && page.contains("ui.loadMore({shown,total:list.length"));
    assert!(page.contains("filter=bad.length?'failed':'all'"), "after Run all, the failed ones are shown first");
    assert!(page.contains("ui.confirm({title:'Delete the test case") && page.contains("tone:'danger'"));
    assert!(page.contains("Results are kept only while this page is open."), "results are not stored");
    assert!(page.contains("results:new Map()"));
    // a failure's sentences are shown as full-width banners in the opened row (no narrow table column any more)
    assert!(page.contains("(r.failures||[]).map(f=>ui.banner({tone:'danger',text:String(f).replace(/\\x60/g,'')}))"));
    assert!(!page.contains("cardsOnPhone:true,empty:ui.empty({title:'No test cases yet."), "the cases are a list, not a table");
    // plain words for the form's parts; no internal names such as given, when or expect as labels
    for words in ["Records that exist first", "What happens", "What should be true afterwards", "Add a record that exists first", "As text"] {
        assert!(page.contains(words), "missing words: {words}");
    }
    for internal in ["label:'Given'", "label:'When'", "label:'Expect'", "heading('given'", "heading('expect'"] {
        assert!(!page.contains(internal), "an internal name as a label: {internal}");
    }
    // the form writes the text; the text is what Check runs and Save keeps; a hand edit stops the form rewriting it
    assert!(page.contains("ui.textarea({code:true})") && page.contains("ui.el('pre','code-view'") && page.contains("className:'read-section'"));
    assert!(page.contains("caseRead(ta.value)") && page.contains("caseText([c])") && page.contains("label:'Use the form again'"));
    assert!(page.contains("label:'Check'") && page.contains("label:'Save',kind:'primary'"));
    // the trial: pick a rule and a record with the record picker, show the trace, draft, then save only on Save
    assert!(page.contains("ui.refPicker({entity:a.entity") && page.contains("tryIt.disabled=!v"), "Try waits for a record");
    for words in ["Named values", "What happens, in order", "What would run next", "Looked for a ", "Ran", "'Skipped: '", "Nothing is saved until you press Save.", "label:'Save as a test case'", "label:'Save the test case'"] {
        assert!(page.contains(words), "missing words: {words}");
    }
    assert!(page.contains("ui.el('dl','meta-list')"), "named values are a label and value list");
    assert!(page.contains("The draft differs from the real run") && page.contains("Made-up values replaced "));
    // errors appear inside the card that caused them; no inline styles, raw HTML or native dialogs
    assert!(page.contains("er.append(ui.banner({tone:'danger',text:e.message}))"));
    assert!(!page.contains("innerHTML") && !page.contains("style=\""));
    // a record is named by its label (its id only as a hover title), and a rule by its title
    assert!(page.contains("const recordRef=(e,id)=>") && page.contains("{title:id}") && page.contains("ctx.names[x.automation]"));
}

#[test]
fn ui_automations_page_lists_rules_and_failed_runs() {
    let pages = UI.split_once("const PAGES=").unwrap().1.split_once(';').unwrap().0;
    assert!(pages.contains("Automations:()=>automationsPage()"));
    // in the Build menu after Tests, only when the contract has rules (the start-up call sets hasAutos)
    assert!(UI.contains("item('Tests',b);if(hasAutos)item('Automations',b)"));
    assert!(UI.contains("hasAutos=((await api('GET','/automations')).items||[]).length>0"));
    let page = UI.split_once("// Build > Automations: which rules have failed").unwrap().1.split_once("// Settings > Connectors:").unwrap().0;
    for card in ["ui.card({title:'Rules'})", "ui.card({title:'Failed runs'})"] {
        assert!(page.contains(card), "missing card: {card}");
    }
    // only the existing REST calls
    for call in ["api('GET','/automations')", "api('GET','/automations/runs?status=failed&limit=100')", "'/automations/runs/'+encodeURIComponent(r.id)+'/retry'", "'/automations/'+encodeURIComponent(r.name)+'/paused',{paused:!r.paused}"] {
        assert!(page.contains(call), "missing REST call: {call}");
    }
    // both tables turn into cards on a phone
    assert_eq!(page.matches("cardsOnPhone:true").count(), 2);
    // the hint, the empty state, the counts and the row actions
    for words in ["When a rule fails, owners are notified. You can also ask your AI client to check failed rules and propose a fix.", "No rule has failed.", "title:'Done'", "title:'Skipped'", "title:'Failed'", "label:'Try the rule'", "label:'Run again'", "label:r.paused?'Resume':'Pause'", "tone:'danger'"] {
        assert!(page.contains(words), "missing words: {words}");
    }
    // pausing asks first; running again refreshes both cards; errors stay inside the card
    assert!(page.contains("if(!r.paused&&!await ui.confirm(") && page.contains("confirmLabel:'Pause'"));
    assert!(page.contains("await refresh()") && page.contains("rulesEr.append(say(e))") && page.contains("failedEr.append(say(e))"));
    // Pause, Resume and Run again are the owner's
    assert!(page.contains("const owner=can('owner')") && page.contains("...(owner?[{key:'act',title:'Actions'}]:[])"));
    // plain words: a rule by its title, a record by its label, backticks stripped, no internal names as labels
    assert!(page.contains("titleOf(r.automation)") && page.contains("lab(r.entity,r.record_id)") && page.contains("replace(/\\x60/g,'')") && page.contains("'Step '+(r.step+1)"));
    for internal in ["title:'automation'", "title:'Trigger'", "title:'Entity'", "title:'Status'", "title:'record_id'"] {
        assert!(!page.contains(internal), "an internal name as a label: {internal}");
    }
    assert!(!page.contains("innerHTML") && !page.contains("style=\""));
    // "Try the rule" hands a rule and a record to the Tests page's Try a rule card, which runs it once
    assert!(page.contains("triedPreset={rule:r.automation,id:r.record_id};go('#/Tests')"));
    let tests = UI.split_once("function testsTryCard(ctx){").unwrap().1.split_once("async function testsPage()").unwrap().0;
    assert!(tests.contains("const preset=triedPreset;triedPreset=null;") && tests.contains("paintPicker(preset.id);tryIt.click()"));
}

#[test]
fn ui_tests_page_reads_and_writes_cases_as_text_without_a_library() {
    assert!(UI.contains("function caseText(cases){") && UI.contains("function caseRead(text){"));
    // the round trip over an app's case files (KEELSON_CASES_DIR) is checked by `node --test ui/case-text.test.cjs`
    let test = include_str!("../../../ui/case-text.test.cjs");
    assert!(test.contains("caseRead(caseText(cases))"));
}

#[test]
fn ui_honours_a_connector_entitys_marks() {
    // /meta marks them (can.create and can.delete false, `from:` fields readonly); the screens obey
    assert!(UI.contains("canNew=!aud&&(!e.can||e.can.create)"), "no New on the list");
    assert!(UI.contains("delOK=!!rec&&cando.delete"), "no Delete on a record");
    assert!(UI.contains("f.readonly||f.read_only"), "read-only fields are not editable");
    assert!(UI.contains("!meta.entities[n].can.create"), "#/Entity/new is refused too");
}

#[test]
fn ui_calendar_views_have_their_own_route_and_use_the_view_endpoint() {
    assert!(UI.contains("summaryViews=views.filter(v=>!v.layout)"));
    assert!(UI.contains("calendarViews=views.filter(v=>v.layout==='calendar')"));
    let route = UI.split_once("async function route(){").unwrap().1.split_once("function firstEntity()").unwrap().0;
    let calendar = route.find("if(n==='Calendar'&&id){const view=calendarViews.find(v=>v.name===id);if(view){await calendarPage(view,q);return}}").unwrap();
    assert!(calendar < route.find("if(!meta.entities[n])").unwrap());
    assert!(route.contains("if(id)return openRecord(n,id==='new'?null:id)"));
    let nav = UI.split_once("function nav(){").unwrap().1.split_once("// Lists come one page").unwrap().0;
    assert!(nav.contains("current:v===currentCal") && nav.contains("holds(x.items)"));
    assert!(nav.contains("if(!holds(tree,v.on))calItem(v,side)"));
    let palette = UI.split_once("function palette(){").unwrap().1.split_once("document.addEventListener('keydown'").unwrap().0;
    assert!(palette.contains("k:'Calendar',h:calHref(v)"));
    let page = UI.split_once("async function calendarPage(").unwrap().1.split_once("// Summaries use the startup catalogue").unwrap().0;
    for helper in ["pageHeader", "toolbar", "button", "segmented", "select", "refPicker", "skeleton", "chip", "listItem", "sheet", "empty", "banner"] {
        assert!(page.contains(&format!("ui.{helper}(")), "calendar is missing {helper}");
    }
    for part in ["calRange(at,show,phone)", "p.set('from',from);p.set('to',to)", "go(address(", "isPhone()",
        "my===calendarSeq&&cur===base&&page.isConnected&&location.hash===hash", "await api('GET','/views/'+encodeURIComponent(v.name)",
        "ui.el('table',", "scope:'col'", "scope:'row'", "items.slice(0,3)", "items.length>3", "data.truncated", "Nothing in this period."] {
        assert!(page.contains(part), "calendar is missing {part}");
    }
    assert_eq!(page.matches("api(").count(), 1);
    let test = include_str!("../../../ui/calendar.test.cjs");
    assert!(test.contains("// calendar-helpers:start") && test.contains("vm.runInContext"));
}

#[test]
fn ui_summaries_use_views_and_record_lists_only() {
    assert!(UI.contains("Summaries:()=>summariesPage()"));
    assert!(UI.contains("if(summaryViews.length)item('Summaries',side)"));
    assert_eq!(UI.matches("api('GET','/views')").count(), 1);
    let page = UI.split_once("async function summariesPage(){").unwrap().1
        .split_once("async function backupsPage(){").unwrap().0;
    for helper in ["pageHeader", "input", "field", "card", "table", "sheet", "skeleton", "banner"] {
        assert!(page.contains(&format!("ui.{helper}(")), "{helper}");
    }
    assert!(page.contains("cardsOnPhone:true"));
    assert!(page.contains("filter(m=>!m.hidden)"));
    assert!(page.contains("JSON.stringify(r[g]??null)"));
    // a drill-down is a table of the entity's list columns, a page (at most 50 ids) fetched when shown
    assert!(page.contains("size=20"));
    assert!(page.contains("ids.slice(from,from+size)"));
    assert!(page.contains("listFields(ent).filter(k=>!fixed.has(k))"));
    for helper in ["pager", "loadMore"] {
        assert!(page.contains(&format!("ui.{helper}(")), "{helper}");
    }
    assert!(page.contains("'id.in'"));
    assert!(page.contains("labels:'1'"));
    assert!(page.contains("maxima.get(key(r))"));
    // a phone gets compact rows under a heading per currency; totals add cents within one currency, never when groups were cut
    assert!(page.contains("else if(isPhone()&&lead)"));
    assert!(page.contains("if(isPhone()&&!rows.length)"));
    assert!(page.contains("ui.listItem({"));
    assert!(page.contains("parts.set(key(r),[])"));
    assert!(page.contains("Math.round((Number(r[k])||0)*100)"));
    assert!(page.contains("data.truncated?null:"));
    // a null group is named after its field, never "None"
    assert!(page.contains("none=k=>'No '+colName(k).toLowerCase()"));
    assert!(!page.contains("'None'"));
    // the period bar shows only when a view has a date, and says which ones it bounds
    assert!(page.contains("summaryViews.filter(v=>v.date)"));
    assert!(page.contains("label:'From',control:from") && page.contains("label:'To',control:to"));
    assert!(page.contains("go('#/Summaries'"));
    assert!(page.contains("if(v.date)"));
    assert!(page.contains("liveScreen(summaryViews.map(v=>v.on),30000,true)"));
    assert!(page.contains("livePageReady(livePage,") && page.contains("keepView(content,()=>paint(data))"));
    assert!(page.contains("endpoint=(v,p)=>'/views/'"));
    for call in page.split("api(").skip(1) {
        assert!(call.starts_with("'GET',endpoint(v,p)") ||
            call.starts_with("'GET',url") ||
            call.starts_with("'GET','/records/'"), "unexpected API call: {call}");
    }
    assert_eq!(page.matches(".style.").count(), 1);
    assert!(page.contains(".style.setProperty('--share',"));
}
