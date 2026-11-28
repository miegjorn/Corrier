//! Auto-provisioning decisions (issue #9): when a human invites an agent's virtual user
//! (`@_corrier_<component>:<server>`) to a room, the read gateway joins it and records the
//! route itself. This module is the pure part: parsing member events, the sender allow-list
//! and the decision. No network, so it is fully unit-testable.

use crate::registration::VIRTUAL_USER_PREFIX;

/// An `m.room.member` event relevant to provisioning.
#[derive(Debug, Clone, PartialEq)]
pub struct MemberEvent {
    pub room_id: String,
    /// Who caused the change (the inviter for an invite).
    pub sender: String,
    /// The user the membership change is about (the invitee for an invite).
    pub state_key: String,
    /// `invite`, `join`, `leave`, `ban`, ...
    pub membership: String,
}

/// Extract every `m.room.member` event from an AS transaction body.
pub fn parse_member_events(body: &serde_json::Value) -> Vec<MemberEvent> {
    let Some(events) = body["events"].as_array() else {
        return vec![];
    };
    events
        .iter()
        .filter(|ev| ev["type"].as_str() == Some("m.room.member"))
        .filter_map(|ev| {
            let room_id = ev["room_id"].as_str()?.to_string();
            let sender = ev["sender"].as_str()?.to_string();
            let state_key = ev["state_key"].as_str()?.to_string();
            let membership = ev["content"]["membership"].as_str()?.to_string();
            if room_id.is_empty() || state_key.is_empty() {
                return None;
            }
            Some(MemberEvent { room_id, sender, state_key, membership })
        })
        .collect()
}

/// `@_corrier_guilhem:occitane.guilhem` -> `Some("guilhem")`; anything else -> `None`.
pub fn component_of_virtual_user(user_id: &str) -> Option<String> {
    let rest = user_id.strip_prefix('@')?.strip_prefix(VIRTUAL_USER_PREFIX)?;
    let (component, server) = rest.split_once(':')?;
    if component.is_empty() || server.is_empty() {
        return None;
    }
    Some(component.to_string())
}

/// Who may provision agents into a room by inviting them. Deny by default: an empty list allows
/// nobody. Entries are an exact MXID (`@pierre-luc:occitane.guilhem`) or a server wildcard
/// (`@*:occitane.guilhem`). An AS virtual user is never allowed to provision.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AllowList(Vec<String>);

impl AllowList {
    /// Parse a comma-separated list; blanks are dropped.
    pub fn parse(raw: &str) -> Self {
        AllowList(raw.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
    }

    pub fn is_allowed(&self, sender: &str) -> bool {
        if sender.starts_with(&format!("@{}", VIRTUAL_USER_PREFIX)) {
            return false;
        }
        let server = sender.rsplit_once(':').map(|(_, s)| s);
        self.0.iter().any(|entry| {
            entry == sender
                || entry
                    .strip_prefix("@*:")
                    .is_some_and(|wild| server == Some(wild))
        })
    }
}

/// What the read gateway should do about one member event.
#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    /// Join the virtual user into the room and add its route.
    Provision { component: String, room_id: String },
    /// Remove the component's route from the room.
    Deprovision { component: String, room_id: String },
    /// Do nothing; `reason` goes in the audit log.
    Ignore { reason: &'static str },
}

/// Decide what to do with `ev`. `known_components` is the configured component set.
pub fn decide(ev: &MemberEvent, allow: &AllowList, known_components: &[String]) -> Decision {
    let Some(component) = component_of_virtual_user(&ev.state_key) else {
        return Decision::Ignore { reason: "not a corrier virtual user" };
    };
    if !known_components.iter().any(|c| c == &component) {
        return Decision::Ignore { reason: "unknown component" };
    }
    match ev.membership.as_str() {
        "invite" => {
            if allow.is_allowed(&ev.sender) {
                Decision::Provision { component, room_id: ev.room_id.clone() }
            } else {
                Decision::Ignore { reason: "sender not allowed" }
            }
        }
        "leave" | "ban" => Decision::Deprovision { component, room_id: ev.room_id.clone() },
        _ => Decision::Ignore { reason: "membership not handled" },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(sender: &str, state_key: &str, membership: &str) -> MemberEvent {
        MemberEvent {
            room_id: "!r:occitane.guilhem".into(),
            sender: sender.into(),
            state_key: state_key.into(),
            membership: membership.into(),
        }
    }

    fn known() -> Vec<String> {
        vec!["guilhem".to_string(), "caissa".to_string()]
    }

    const HUMAN: &str = "@pierre-luc:occitane.guilhem";
    const GUILHEM: &str = "@_corrier_guilhem:occitane.guilhem";

    #[test]
    fn parses_member_events_and_skips_others() {
        let body = serde_json::json!({"events": [
            {"type":"m.room.member","room_id":"!r:s","sender":HUMAN,"state_key":GUILHEM,"content":{"membership":"invite"}},
            {"type":"m.room.message","room_id":"!r:s","sender":HUMAN,"content":{"body":"hi"}},
            {"type":"m.room.member","room_id":"!r:s","sender":HUMAN,"content":{"membership":"invite"}}
        ]});
        let evs = parse_member_events(&body);
        assert_eq!(
            evs,
            vec![MemberEvent {
                room_id: "!r:s".into(),
                sender: HUMAN.into(),
                state_key: GUILHEM.into(),
                membership: "invite".into(),
            }]
        );
    }

    #[test]
    fn component_of_virtual_user_extracts_name() {
        assert_eq!(component_of_virtual_user(GUILHEM), Some("guilhem".to_string()));
    }

    #[test]
    fn component_of_virtual_user_rejects_real_users_and_malformed() {
        assert_eq!(component_of_virtual_user(HUMAN), None);
        assert_eq!(component_of_virtual_user("@_corrier_:s"), None);
        assert_eq!(component_of_virtual_user("@_corrier_guilhem"), None);
        assert_eq!(component_of_virtual_user("_corrier_guilhem:s"), None);
    }

    #[test]
    fn empty_allow_list_denies_everyone() {
        assert!(!AllowList::parse("").is_allowed(HUMAN));
        assert!(!AllowList::default().is_allowed(HUMAN));
    }

    #[test]
    fn allow_list_matches_exact_and_server_wildcard() {
        let a = AllowList::parse(" @pierre-luc:occitane.guilhem , @*:trusted.org ");
        assert!(a.is_allowed(HUMAN));
        assert!(!a.is_allowed("@other:occitane.guilhem"));
        assert!(a.is_allowed("@anyone:trusted.org"));
        assert!(!a.is_allowed("@anyone:evil.org"));
    }

    #[test]
    fn virtual_users_are_never_allowed_even_with_wildcard() {
        let a = AllowList::parse("@*:occitane.guilhem");
        assert!(!a.is_allowed(GUILHEM));
    }

    #[test]
    fn allowed_invite_of_known_component_provisions() {
        let a = AllowList::parse(HUMAN);
        assert_eq!(
            decide(&ev(HUMAN, GUILHEM, "invite"), &a, &known()),
            Decision::Provision { component: "guilhem".into(), room_id: "!r:occitane.guilhem".into() }
        );
    }

    #[test]
    fn invite_from_disallowed_sender_is_ignored() {
        let a = AllowList::parse(HUMAN);
        assert_eq!(
            decide(&ev("@mallory:evil.org", GUILHEM, "invite"), &a, &known()),
            Decision::Ignore { reason: "sender not allowed" }
        );
    }

    #[test]
    fn invite_with_no_allow_list_is_ignored() {
        assert_eq!(
            decide(&ev(HUMAN, GUILHEM, "invite"), &AllowList::default(), &known()),
            Decision::Ignore { reason: "sender not allowed" }
        );
    }

    #[test]
    fn unknown_component_is_ignored() {
        let a = AllowList::parse(HUMAN);
        assert_eq!(
            decide(&ev(HUMAN, "@_corrier_mallory:occitane.guilhem", "invite"), &a, &known()),
            Decision::Ignore { reason: "unknown component" }
        );
    }

    #[test]
    fn invite_of_a_real_user_is_ignored() {
        let a = AllowList::parse(HUMAN);
        assert_eq!(
            decide(&ev(HUMAN, "@someone:occitane.guilhem", "invite"), &a, &known()),
            Decision::Ignore { reason: "not a corrier virtual user" }
        );
    }

    #[test]
    fn leave_and_ban_deprovision_regardless_of_sender() {
        let a = AllowList::default();
        for m in ["leave", "ban"] {
            assert_eq!(
                decide(&ev("@someone:x", GUILHEM, m), &a, &known()),
                Decision::Deprovision { component: "guilhem".into(), room_id: "!r:occitane.guilhem".into() }
            );
        }
    }

    #[test]
    fn join_of_virtual_user_is_ignored() {
        let a = AllowList::parse(HUMAN);
        assert_eq!(
            decide(&ev(GUILHEM, GUILHEM, "join"), &a, &known()),
            Decision::Ignore { reason: "membership not handled" }
        );
    }
}
