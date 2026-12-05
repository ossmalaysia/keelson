//! The description of the Microsoft 365 mail connector (`microsoft365.mail`):
//! its facts and its contract options. Pure data, in every build. The puller
//! that reads the mailbox through Microsoft Graph is the host's
//! (`keelson` crate, connector_m365.rs).
use super::{Connector, Fact, FactType, REMOVED};
use serde_json::{Map, Value};

pub const NAME: &str = "microsoft365.mail";

/// The folders a contract may name, and Graph's well-known name for each.
pub const FOLDERS: [(&str, &str); 2] = [("inbox", "inbox"), ("sent", "sentitems")];

/// Plain body text is cut at this many bytes (on a character boundary).
pub const TEXT_MAX: usize = 64 * 1024;

/// A file attachment larger than this is named in `attachment_names` only.
pub const ATTACHMENT_MAX: u64 = 25 * 1024 * 1024;

static FACTS: [Fact; 20] = [
    Fact { name: "subject", kind: FactType::Text, always: false },
    Fact { name: "text", kind: FactType::Text, always: false },
    Fact { name: "preview", kind: FactType::Text, always: false },
    Fact { name: "from", kind: FactType::Email, always: false },
    Fact { name: "from_name", kind: FactType::Text, always: false },
    Fact { name: "to", kind: FactType::Text, always: false },
    Fact { name: "cc", kind: FactType::Text, always: false },
    Fact { name: "at", kind: FactType::Datetime, always: true },
    Fact { name: "direction", kind: FactType::Enum(&["IN", "OUT"]), always: true },
    Fact { name: "thread", kind: FactType::Text, always: false },
    Fact { name: "internet_message_id", kind: FactType::Text, always: false },
    Fact { name: "keelson_send", kind: FactType::Text, always: false },
    Fact { name: "attachments", kind: FactType::File { multiple: true }, always: false },
    Fact { name: "attachment_names", kind: FactType::Text, always: false },
    Fact { name: "has_attachments", kind: FactType::Bool, always: true },
    Fact { name: "auto_reply", kind: FactType::Bool, always: true },
    Fact { name: "list_mail", kind: FactType::Bool, always: true },
    Fact { name: "web_link", kind: FactType::Url, always: false },
    Fact { name: "mailbox", kind: FactType::Email, always: true },
    Fact { name: REMOVED, kind: FactType::Bool, always: true },
];

pub struct Description;

pub static DESCRIPTION: Description = Description;

/// The Graph folders a `source` names (`folders`, default both).
pub fn folders(options: &Map<String, Value>) -> Vec<&'static str> {
    let named: Vec<&str> = options.get("folders").and_then(|f| f.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
    FOLDERS.iter().filter(|(n, _)| named.is_empty() || named.contains(n)).map(|(_, g)| *g).collect()
}

impl Connector for Description {
    fn name(&self) -> &'static str {
        NAME
    }
    fn can_send(&self) -> bool { true }
    fn facts(&self) -> &'static [Fact] {
        &FACTS
    }
    fn check_options(&self, options: &Map<String, Value>) -> Vec<String> {
        let mut errs = vec![];
        for (k, v) in options {
            if k != "folders" {
                errs.push(format!("`{}` is not an option of {} (it takes: folders)", k, NAME));
                continue;
            }
            let list = v.as_array().filter(|a| !a.is_empty());
            let ok = list.map(|a| a.iter().all(|x| x.as_str().map(|s| FOLDERS.iter().any(|(n, _)| *n == s)).unwrap_or(false))).unwrap_or(false);
            if !ok {
                errs.push("`folders` must be a list of inbox and sent, e.g. [inbox, sent]".into());
            }
        }
        errs
    }
}
