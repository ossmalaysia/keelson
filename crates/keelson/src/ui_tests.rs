//! Design-system checks: no browser or network required.
use std::collections::BTreeMap;

const UI: &str = include_str!("../../../ui/index.html");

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
    let inbox = UI.split_once("async function approvalsPage()").unwrap().1
        .split_once("// Search and go to").unwrap().0;
    for required in ["ui.card(", "ui.counter(j.count)", "ui.el('dl','meta-list')",
        "ui.el('dt','',ftitle(it.entity,k))", "ui.el('dd','',value)",
        "fmt(k,v,it.entity)", "humanEnum(String(it.state))", "ui.toneFor(it.entity,E.lifecycle?.field,it.state)",
        "!primaryUsed", "negative?'danger-secondary'", "ui.formError(errors)"] {
        assert!(inbox.contains(required), "missing inbox contract: {required}");
    }
    assert!(UI.contains("(Object.is(v,-0)?0:v).toLocaleString"));
    assert!(UI.contains("f.type==='money'&&typeof v==='number')return money(v)"));
}

#[test]
fn ui_notifications_unread_and_push_toggle() {
    let notices = UI.split_once("async function notificationsPage()").unwrap().1
        .split_once("// The approval inbox").unwrap().0;
    for required in ["ui.pageHeader(", "ui.card({flush:true,body:list})", "'notice-item'",
        "if(!n.read_at)", "a.dataset.unread=''", "'field-label is-sr','Unread'", "ui.empty(",
        "'/notifications/read-all'", "encodeURIComponent(n.id)+'/read'", "openUrl(n.url)"] {
        assert!(notices.contains(required), "missing notification contract: {required}");
    }
    assert!(UI.contains(".notice-item[data-unread]::before"));
    assert!(UI.contains("@media (hover:hover){.notice-item:hover"));
    let push = UI.split_once("async function pushBox()").unwrap().1
        .split_once("async function notificationsPage()").unwrap().0;
    for required in ["ui.card(", "ui.toggle(", "checked:!!sub", "ui.formError(errors)",
        "Notification.requestPermission()", "sub.unsubscribe()", "sub.toJSON()"] {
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
        "cardsOnPhone:true", "ui.el('dl','meta-list')",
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
                    "chip-" => &["neutral", "info", "success", "warning", "danger", "accent"],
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
