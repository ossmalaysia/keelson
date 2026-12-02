//! `keelson skills install`: the guides land where each AI tool reads them,
//! and the user's own text in AGENTS.md / GEMINI.md is never lost.
use crate::migrate_tests::Dir;
use crate::skills_cli::{install, install_cmd, parse_for, section, upsert_section, Tool, ALL};
use keelson_core::guides;

fn read(d: &Dir, rel: &str) -> String {
    std::fs::read_to_string(d.path(rel)).unwrap_or_else(|e| panic!("{}: {}", rel, e))
}

#[test]
fn for_takes_one_tool_a_list_or_all() {
    assert_eq!(parse_for("all").unwrap(), ALL);
    assert_eq!(parse_for("cursor,claude,cursor").unwrap(), [Tool::Cursor, Tool::Claude]);
    assert_eq!(parse_for("codex").unwrap(), [Tool::Agents]);
    assert!(parse_for("chatbot").unwrap_err().contains("unknown tool `chatbot`"));
    assert!(parse_for("").is_err());
}

#[test]
fn every_tool_gets_the_guides_in_its_own_place() {
    let d = Dir::new("skills-all");
    install(&d.0, &ALL).unwrap();
    for f in ["AGENTS.md", "GEMINI.md"] {
        let s = read(&d, f);
        assert!(s.starts_with("<!-- keelson:begin") && s.contains(".keelson/guides/keelson.md") && s.contains(guides::BUILD_URI), "{}", s);
        assert!(s.len() < 4096, "a short section: these files are read in full every session");
    }
    assert_eq!(read(&d, ".keelson/guides/keelson.md"), guides::body(guides::BUILD));
    assert_eq!(read(&d, ".keelson/guides/port.md"), guides::body(guides::PORT));
    assert_eq!(read(&d, ".claude/skills/keelson/SKILL.md"), guides::BUILD, "a Claude Code skill keeps its front matter");
    assert_eq!(read(&d, ".claude/skills/keelson-port/SKILL.md"), guides::PORT);
    let rule = read(&d, ".cursor/rules/keelson-port.mdc");
    assert!(rule.starts_with("---\ndescription: Port an existing app") && rule.contains("\nalwaysApply: false\n---\n\n# Port an existing app"), "{}", &rule[..300]);
    assert!(!rule.contains("\nname: keelson-port"), "Cursor's own front matter, not the skill's");
}

#[test]
fn one_tool_writes_only_its_own_files() {
    let d = Dir::new("skills-cursor");
    install(&d.0, &[Tool::Cursor]).unwrap();
    assert!(d.path(".cursor/rules/keelson.mdc").exists());
    for f in ["AGENTS.md", "GEMINI.md", ".claude", ".keelson"] {
        assert!(!d.path(f).exists(), "{}", f);
    }
}

#[test]
fn installing_twice_leaves_one_section_and_keeps_the_users_text() {
    let d = Dir::new("skills-twice");
    let mine = "# Our project\n\nUse tabs. Never touch prod.\n";
    std::fs::write(d.path("AGENTS.md"), mine).unwrap();
    std::fs::write(d.path("GEMINI.md"), "no newline at the end").unwrap();
    install(&d.0, &[Tool::Agents, Tool::Gemini]).unwrap();
    let once = read(&d, "AGENTS.md");
    assert!(once.starts_with(mine), "the user's text comes first, unchanged");
    assert_eq!(once, format!("{}\n{}\n", mine, section()));
    assert_eq!(read(&d, "GEMINI.md"), format!("no newline at the end\n\n{}\n", section()));

    // the user adds below the section; a second install changes nothing
    let edited = format!("{}\n## Later notes\nKeep me.\n", once);
    std::fs::write(d.path("AGENTS.md"), &edited).unwrap();
    install(&d.0, &[Tool::Agents, Tool::Gemini]).unwrap();
    assert_eq!(read(&d, "AGENTS.md"), edited, "byte for byte");
    assert_eq!(read(&d, "AGENTS.md").matches("<!-- keelson:begin").count(), 1);

    // an old section is replaced in place, the text around it kept
    let stale = edited.replace("## Keelson", "## Keelson (old)");
    std::fs::write(d.path("AGENTS.md"), &stale).unwrap();
    install(&d.0, &[Tool::Agents]).unwrap();
    assert_eq!(read(&d, "AGENTS.md"), edited);
}

#[test]
fn broken_markers_are_refused_not_guessed() {
    assert!(upsert_section("a\n<!-- keelson:begin x -->\nb\n", "S").unwrap_err().contains("markers"));
    assert!(upsert_section("<!-- keelson:end -->\n<!-- keelson:begin -->", "S").is_err());
    let two = format!("{}\n{}\n", section(), section());
    assert!(upsert_section(&two, &section()).is_err());
    let d = Dir::new("skills-broken");
    std::fs::write(d.path("AGENTS.md"), "mine\n<!-- keelson:begin -->\n").unwrap();
    assert!(install(&d.0, &[Tool::Agents]).unwrap_err().contains("AGENTS.md"));
    assert_eq!(read(&d, "AGENTS.md"), "mine\n<!-- keelson:begin -->\n", "left as it was");
}

#[test]
fn claude_skill_is_still_the_claude_install() {
    // `keelson claude-skill [dir]` runs this with --for claude as the default
    let d = Dir::new("skills-alias");
    assert_eq!(install_cmd(&[d.s("")], "claude"), 0);
    assert!(read(&d, ".claude/skills/keelson/SKILL.md").contains("keelson propose"));
    assert!(!d.path("AGENTS.md").exists());
    let d = Dir::new("skills-for");
    assert_eq!(install_cmd(&["--for".into(), "agents".into(), d.s("")], "all"), 0, "--for's value is not taken as the folder");
    assert!(d.path("AGENTS.md").exists() && !d.path(".claude").exists());
    assert_eq!(install_cmd(&["--for".into(), "nope".into()], "all"), 2);
}
