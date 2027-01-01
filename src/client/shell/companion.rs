//! sirmedia: a companion app around the terminal (term-app) draws the mobile header, the
//! switcher and the notifications itself. Enabled with `HERDR_COMPANION=1`.
//!
//! Herdr → app: `OSC 7717 ; <json> ST`, a full state on every change (`"type":"state"`) and
//! notifications with their pane (`"type":"notify"`). Only ASCII, so no terminal can trip over it.
//! App → herdr: `OSC 7717 ; focus ; <machine> ; <pane> ST`, `workspace ; <machine> ; <id>`, `menu`.

use super::*;
use serde_json::{json, Value};

/// Bytes the app's terminal accepts in one sequence, with room for the envelope.
const MAX_STATE_BYTES: usize = 15_000;

#[cfg(not(test))]
pub(super) fn requested() -> bool {
    std::env::var_os("HERDR_COMPANION").is_some_and(|value| value == "1")
}

#[cfg(test)]
pub(super) fn requested() -> bool {
    false
}

fn encode(value: &Value) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for unit in value.to_string().encode_utf16() {
        match u8::try_from(unit) {
            Ok(byte @ 0x20..=0x7e) => out.push(char::from(byte)),
            _ => {
                let _ = write!(out, "\\u{unit:04x}");
            }
        }
    }
    out
}

fn sequence(encoded: &str) -> Vec<u8> {
    format!("\x1b]7717;{encoded}\x1b\\").into_bytes()
}

pub(super) fn notification(endpoint_id: &ClientEndpointId, event: &SemanticNotification) -> Vec<u8> {
    sequence(&encode(&json!({
        "type": "notify",
        "title": short(&event.title),
        "body": event.body.as_deref().map(short),
        "machine": endpoint_id.storage_key(),
        "pane": event.pane_id,
        "waiting": event.kind == SemanticNotificationKind::NeedsAttention,
    })))
}

fn short(text: &str) -> String {
    crate::ui::truncate_end(text, 80)
}

fn hex(color: ratatui::style::Color) -> Option<String> {
    match color {
        ratatui::style::Color::Rgb(r, g, b) => Some(format!("#{r:02x}{g:02x}{b:02x}")),
        _ => None,
    }
}

impl ClientShellState {
    /// The sequence for the app, if anything it shows has changed since the last call.
    pub(crate) fn companion_update(&mut self) -> Option<Vec<u8>> {
        if !self.config.companion {
            return None;
        }
        let encoded = self.companion_state_json();
        if self.companion_state.as_ref() == Some(&encoded) {
            return None;
        }
        let output = sequence(&encoded);
        self.companion_state = Some(encoded);
        Some(output)
    }

    fn companion_state_json(&self) -> String {
        let machines = self
            .endpoints
            .iter()
            .map(|endpoint| {
                let color = self
                    .config
                    .spaces
                    .machine_heading_style(&endpoint.label)
                    .and_then(|style| style.fg)
                    .and_then(|color| hex(color.ratatui()));
                json!({
                    "id": endpoint.endpoint_id.storage_key(),
                    "label": endpoint.label,
                    "color": color,
                    "online": endpoint.status == ClientEndpointStatus::Online,
                })
            })
            .collect::<Vec<_>>();
        let here = self.snapshot.as_deref().map(|snapshot| {
            let workspace = snapshot
                .workspaces
                .iter()
                .find(|workspace| Some(&workspace.workspace_id) == snapshot.focused_workspace_id.as_ref());
            let tab = snapshot
                .tabs
                .iter()
                .find(|tab| Some(&tab.tab_id) == snapshot.focused_tab_id.as_ref());
            let tabs = snapshot
                .tabs
                .iter()
                .filter(|tab| Some(&tab.workspace_id) == snapshot.focused_workspace_id.as_ref())
                .count();
            json!({
                "machine": self.active_endpoint_id.storage_key(),
                "pane": snapshot.focused_pane_id,
                "workspace": workspace.map(|workspace| short(&workspace.label)),
                "tab": tab.filter(|tab| tab.custom_label || tabs > 1).map(|tab| short(&tab.label)),
                "tabs": tabs,
            })
        });
        let mut agents = Vec::new();
        let mut workspaces = Vec::new();
        for endpoint in super::aggregate_navigation::cached_endpoint_snapshots(&self.endpoints) {
            // The visible machine is newest in `snapshot`.
            let snapshot = match self.snapshot.as_deref() {
                Some(snapshot) if *endpoint.endpoint_id == self.active_endpoint_id => snapshot,
                _ => endpoint.snapshot,
            };
            let machine = endpoint.endpoint_id.storage_key();
            for workspace in &snapshot.workspaces {
                workspaces.push(json!({
                    "machine": machine,
                    "id": workspace.workspace_id,
                    "label": short(&workspace.label),
                    "branch": workspace.branch.as_deref().map(short),
                }));
            }
            for agent in &snapshot.agents {
                let tab = snapshot.tabs.iter().find(|tab| tab.tab_id == agent.tab_id);
                let workspace = snapshot
                    .workspaces
                    .iter()
                    .find(|workspace| workspace.workspace_id == agent.workspace_id);
                let recency = endpoint
                    .agent_recency
                    .get(&agent.pane_id)
                    .copied()
                    .unwrap_or_default();
                let status = if endpoint.stale() {
                    "offline"
                } else {
                    status_text(agent.agent_status)
                };
                let rank = super::mobile::attention_rank(agent.agent_status, endpoint.stale());
                agents.push((
                    (std::cmp::Reverse(rank), std::cmp::Reverse(recency)),
                    json!({
                        "machine": machine,
                        "pane": agent.pane_id,
                        "workspace": workspace.map(|workspace| short(&workspace.label)),
                        "tab": tab.filter(|tab| tab.custom_label).map(|tab| short(&tab.label)),
                        "agent": agent.agent,
                        "name": agent.name.as_deref().map(short),
                        "title": agent.terminal_title_stripped.as_deref().map(short),
                        "status": status,
                    }),
                ));
            }
        }
        agents.sort_by_key(|(key, _)| *key);
        let mut agents = agents.into_iter().map(|(_, agent)| agent).collect::<Vec<_>>();
        // Too much for one sequence: drop the quietest entries, never a waiting agent.
        loop {
            let encoded = encode(&json!({
                "type": "state",
                "machines": machines,
                "here": here,
                "agents": agents,
                "workspaces": workspaces,
            }));
            if encoded.len() <= MAX_STATE_BYTES {
                return encoded;
            }
            if workspaces.pop().is_none() && agents.pop().is_none() {
                return encoded;
            }
        }
    }

    pub(super) fn handle_companion_command(
        &mut self,
        command: &str,
        outcome: &mut ClientShellInput,
    ) {
        if !self.config.companion {
            return;
        }
        let parts = command.splitn(3, ';').collect::<Vec<_>>();
        let (machine, target) = match parts.as_slice() {
            ["menu"] => {
                self.mobile_switcher_scroll = 0;
                self.reveal_mobile_workspace = false;
                self.pending_workspace_highlight = None;
                self.mode = ClientShellMode::Navigate;
                self.navigate_workspace_id = self.focused_navigation_target();
                outcome.repaint = true;
                return;
            }
            ["focus", machine, pane] => (
                *machine,
                ClientEndpointFocusTarget::Pane((*pane).to_owned()),
            ),
            ["workspace", machine, id] => (
                *machine,
                ClientEndpointFocusTarget::Workspace((*id).to_owned()),
            ),
            _ => return,
        };
        let Some(endpoint_id) = self
            .endpoints
            .iter()
            .map(|endpoint| &endpoint.endpoint_id)
            .find(|id| id.storage_key() == machine)
            .cloned()
        else {
            return;
        };
        outcome.repaint = true;
        if self.focus_or_activate(endpoint_id, target, outcome) {
            self.mode = ClientShellMode::Terminal;
            self.navigate_workspace_id = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{snapshot, surface};
    use super::*;
    use crate::client::endpoint::{ProfileId, SavedSshEndpoint};
    use crate::protocol::ClientShellAgent;

    fn state() -> (ClientShellState, ClientEndpointId) {
        let mut config = ClientShellConfig::from_config(&crate::config::Config::default());
        config.companion = true;
        let mut state = ClientShellState::new(config);
        let id = ProfileId::parse("0123456789abcdef0123456789abcdef").unwrap();
        let remote_id = ClientEndpointId::Ssh(id.clone());
        state.set_endpoint_catalog(&[SavedSshEndpoint {
            id,
            label: "Build".into(),
            target: "build".into(),
            session: "agents".into(),
            enabled: true,
        }]);
        state.set_endpoint_status(&remote_id, ClientEndpointStatus::Online);
        state.set_snapshot(Box::new(snapshot()));
        state.set_pane_surface(surface());
        let mut remote = snapshot();
        remote.boot_id = "remote-boot".into();
        remote.workspaces[0].label = "Büro \u{9c}".into();
        remote.agents = vec![ClientShellAgent {
            pane_id: "pane_9".into(),
            workspace_id: remote.workspaces[0].workspace_id.clone(),
            tab_id: "tab_1".into(),
            name: None,
            display_agent: None,
            agent: Some("claude".into()),
            title: None,
            terminal_title: None,
            terminal_title_stripped: Some("Frage".into()),
            agent_status: crate::api::schema::AgentStatus::Blocked,
            state_change_seq: 1,
            state_labels: Vec::new(),
            tokens: Vec::new(),
            focused: false,
        }];
        state.set_endpoint_snapshot(&remote_id, Box::new(remote));
        (state, remote_id)
    }

    fn payload(sequence: &[u8]) -> Value {
        assert!(sequence[2..sequence.len() - 2]
            .iter()
            .all(|byte| (0x20..0x7f).contains(byte)));
        let text = std::str::from_utf8(sequence).unwrap();
        let text = text
            .strip_prefix("\x1b]7717;")
            .and_then(|text| text.strip_suffix("\x1b\\"))
            .unwrap();
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn state_is_sent_once_and_lists_waiting_agents_of_every_machine_first() {
        let (mut state, remote_id) = state();
        let value = payload(&state.companion_update().expect("first state"));
        assert_eq!(value["agents"][0]["machine"], remote_id.storage_key());
        assert_eq!(value["agents"][0]["status"], "blocked");
        assert_eq!(value["agents"][0]["workspace"], "Büro \u{9c}");
        assert_eq!(value["here"]["machine"], "local");
        assert_eq!(value["machines"][1]["label"], "Build");
        assert!(state.companion_update().is_none());
        state.set_endpoint_status(&remote_id, ClientEndpointStatus::Reconnecting);
        let value = payload(&state.companion_update().expect("changed state"));
        assert_eq!(value["machines"][1]["online"], false);
    }

    #[test]
    fn state_fits_one_sequence() {
        let (mut state, remote_id) = state();
        let mut remote = state.endpoints[1].snapshot.as_deref().unwrap().clone();
        remote.revision += 1;
        for index in 0..300 {
            let mut agent = remote.agents[0].clone();
            agent.pane_id = format!("pane_{index}");
            agent.agent_status = crate::api::schema::AgentStatus::Idle;
            remote.agents.insert(0, agent);
        }
        state.set_endpoint_snapshot(&remote_id, Box::new(remote));
        let sequence = state.companion_update().expect("state");
        assert!(sequence.len() < 16_000);
        assert_eq!(payload(&sequence)["agents"][0]["status"], "blocked");
    }

    #[test]
    fn focus_command_activates_the_pane_on_its_machine() {
        let (mut state, remote_id) = state();
        let command = format!("\x1b]7717;focus;{};pane_9\x1b\\", remote_id.storage_key());
        let outcome = state
            .handle_raw_events(crate::raw_input::parse_raw_input_bytes_sync(command.as_bytes()));
        assert!(matches!(
            outcome.actions.as_slice(),
            [ClientShellAction::ActivateEndpoint {
                endpoint_id,
                target: Some(ClientEndpointFocusTarget::Pane(pane)),
            }] if *endpoint_id == remote_id && pane == "pane_9"
        ));
        let outcome = state.handle_raw_events(vec![RawInputEvent::Companion(
            "focus;ssh:unknown;pane_9".into(),
        )]);
        assert!(outcome.actions.is_empty() && outcome.requests.is_empty());
    }

    #[test]
    fn commands_need_the_companion_mode() {
        let (mut state, _) = state();
        state.config.companion = false;
        state.handle_raw_events(vec![RawInputEvent::Companion("menu".into())]);
        assert_eq!(state.mode, ClientShellMode::Terminal);
        assert!(state.companion_update().is_none());
        state.config.companion = true;
        state.handle_raw_events(vec![RawInputEvent::Companion("menu".into())]);
        assert_eq!(state.mode, ClientShellMode::Navigate);
    }

    #[test]
    fn panes_get_the_header_rows() {
        let (state, _) = state();
        let layout = state.layout(44, 20);
        assert!(layout.mobile && layout.mobile_header.is_empty());
        assert_eq!(layout.pane_surface, Rect::new(0, 0, 44, 20));
    }
}
