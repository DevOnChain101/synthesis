//! What the conductor may read of a session (conductor.md 3.6).

use synthesis_app::conductor::SessionReport;
use synthesis_view::convo::Item;

use crate::live::{DialogKind, Live};

/// The session's id, the last reply, the last tool names, and the kind and tool of a pending ask (never its input).
pub(crate) fn read(live: &Live) -> (String, SessionReport) {
    let items = &live.convo().items;
    let last_reply = items
        .iter()
        .rev()
        .find_map(|i| match i {
            Item::Assistant { text, .. } => Some(text.chars().take(2000).collect()),
            _ => None,
        })
        .unwrap_or_default();
    let last_tools = items
        .iter()
        .rev()
        .filter_map(|i| match i {
            Item::Tool { name, .. } => Some(name.clone()),
            _ => None,
        })
        .take(5)
        .collect();
    let pending_ask = live.dialogs.iter().find_map(|d| match &d.kind {
        DialogKind::Approval(a) => Some((a.dialog.to_string(), a.tool.clone())),
        DialogKind::Question { .. } => Some(("question".to_string(), String::new())),
        DialogKind::Plan { .. } => Some(("plan".to_string(), String::new())),
        _ => None,
    });
    let report = SessionReport {
        last_reply,
        last_tools,
        pending_ask,
    };
    (live.sid.clone(), report)
}
