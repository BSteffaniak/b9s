// Copied from bdag (packages/app/src/assistant_pick.rs); keep in sync until the shared
// shell is extracted.
//! The assistant's model, reasoning effort, and saved conversations.
//!
//! Both pickers are palette modes (filterable, mouse and keys like every
//! other list). The model and effort are remembered across runs.

use b9s_assistant_models::ModelChoice;
use b9s_theme::Tone;
use bmux_tui_runtime::Update;
use serde::{Deserialize, Serialize};

use crate::commands::fuzzy_score;
use crate::msg::Msg;
use crate::state::{App, Modal, PaletteItem, PaletteMode, PaletteTarget};

/// The remembered model and effort (`[assistant]` in the state file).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Remembered {
    /// `provider/model` (`None`: Bcode's default).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Reasoning effort (`None`: the model's default).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// A palette entry that opens `target`.
const fn palette_item(target: PaletteTarget, label: String, hint: String) -> PaletteItem {
    PaletteItem {
        target,
        label,
        hint,
        key: None,
    }
}

/// How long ago `updated` (epoch seconds) was.
fn updated_ago(updated: f64, now: b9s_kube::models::Timestamp) -> String {
    #[allow(clippy::cast_possible_truncation)] // epoch seconds fit i64
    let at = b9s_kube::models::Timestamp::from_unix(updated as i64);
    crate::view::ago(at, now)
}

/// `$3/$15 per M` for a priced model.
fn price(model: &ModelChoice) -> Option<String> {
    let fmt = |p: f64| {
        if p.fract() == 0.0 {
            format!("${p:.0}")
        } else {
            format!("${p:.2}")
        }
    };
    match (model.input_usd_per_million, model.output_usd_per_million) {
        (Some(i), Some(o)) => Some(format!("{}/{} per M", fmt(i), fmt(o))),
        (Some(i), None) => Some(format!("{} per M in", fmt(i))),
        _ => None,
    }
}

impl App {
    /// Open the model picker.
    pub(crate) fn open_model_picker(&mut self) -> Update<Msg> {
        if self.assistant.models.is_empty() {
            self.toast(Tone::Info, "No models yet (the assistant is connecting)");
            return Update::redraw();
        }
        self.open_picker(PaletteMode::Models, "choose a model");
        // Start on the model in use.
        let current = self.assistant.model.map_or(0, |i| i + 1);
        if let Some(Modal::Palette { rows, .. }) = self.modal.as_mut() {
            rows.selected = current;
        }
        Update::redraw()
    }

    /// Open the conversation picker (refreshing the list behind it).
    #[cfg_attr(not(feature = "assistant"), allow(dead_code))] // opened by the backend
    pub(crate) fn open_conversation_picker(&mut self) -> Update<Msg> {
        self.assistant.delete_armed = None;
        self.open_picker(PaletteMode::Conversations, "find a conversation");
        Update::redraw()
    }

    fn open_picker(&mut self, mode: PaletteMode, placeholder: &str) {
        self.modal = Some(Modal::Palette {
            mode,
            query: crate::field::TextField::new(placeholder),
            items: Vec::new(),
            rows: bmux_tui_components::uniform_list::UniformListState::default(),
        });
        self.refresh_palette();
    }

    /// The model picker's entries: Bcode's default, then every model, best
    /// matches first when filtering; the one in use is marked.
    pub(crate) fn model_items(&self, query: &str) -> Vec<PaletteItem> {
        let q = query.trim();
        let current = self.assistant.model;
        let mark = |on: bool| if on { "● " } else { "  " };
        let mut items = Vec::new();
        if q.is_empty() || fuzzy_score(q, "default").is_some() {
            items.push(palette_item(
                PaletteTarget::Model(None),
                format!("{}Bcode's default", mark(current.is_none())),
                "whatever Bcode is set to".to_owned(),
            ));
        }
        let mut scored: Vec<(i64, usize)> = self
            .assistant
            .models
            .iter()
            .enumerate()
            .filter_map(|(i, m)| {
                if q.is_empty() {
                    return Some((0, i));
                }
                let text = format!("{} {} {}", m.label, m.provider, m.model);
                fuzzy_score(q, &text).map(|s| (s, i))
            })
            .collect();
        if !q.is_empty() {
            scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        }
        items.extend(scored.into_iter().map(|(_, i)| {
            let m = &self.assistant.models[i];
            let mut hint = vec![m.provider.clone()];
            if !m.efforts.is_empty() {
                hint.push(format!("effort {}", m.efforts.join("/")));
            }
            hint.extend(price(m));
            palette_item(
                PaletteTarget::Model(Some(i)),
                format!("{}{}", mark(current == Some(i)), m.label),
                hint.join(" · "),
            )
        }));
        items
    }

    /// The conversation picker's entries: a new one, then saved ones (the
    /// open one marked), newest first, best matches first when filtering.
    pub(crate) fn conversation_items(&self, query: &str) -> Vec<PaletteItem> {
        let q = query.trim();
        let open = self
            .assistant
            .transcript
            .as_ref()
            .map(|t| t.session_id.clone());
        let mut items = vec![palette_item(
            PaletteTarget::NewConversation,
            "＋ New conversation".to_owned(),
            String::new(),
        )];
        let now = self.now();
        let mut scored: Vec<(i64, usize)> = self
            .assistant
            .conversations
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                if q.is_empty() {
                    Some((0, i))
                } else {
                    fuzzy_score(q, &format!("{} {}", c.title, c.session_id)).map(|s| (s, i))
                }
            })
            .collect();
        if !q.is_empty() {
            scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        }
        items.extend(scored.into_iter().map(|(_, i)| {
            let c = &self.assistant.conversations[i];
            let armed = self.assistant.delete_armed.as_deref() == Some(c.session_id.as_str());
            let mark = if open.as_deref() == Some(c.session_id.as_str()) {
                "● "
            } else {
                "  "
            };
            let title = if c.title.trim().is_empty() {
                "untitled".to_owned()
            } else {
                c.title.clone()
            };
            let hint = if armed {
                self.keymap
                    .key(crate::keymap::Action::MenuDelete)
                    .map_or_else(|| "delete?".to_owned(), |k| format!("{k} again deletes"))
            } else {
                updated_ago(c.updated, now)
            };
            palette_item(
                PaletteTarget::Conversation(c.session_id.clone()),
                format!("{mark}{title}"),
                hint,
            )
        }));
        items
    }

    /// Use model `index` (`None`: Bcode's default), keeping the effort when
    /// the new model accepts it.
    pub(crate) fn choose_model(&mut self, index: Option<usize>) -> Update<Msg> {
        self.assistant.model = index.filter(|i| *i < self.assistant.models.len());
        let efforts = self.assistant.model_choice().map_or_default(|m| m.efforts);
        if self
            .assistant
            .effort
            .as_ref()
            .is_some_and(|e| !efforts.contains(e))
        {
            self.assistant.effort = None;
        }
        self.remember_model();
        let label = self
            .assistant
            .model_choice()
            .map_or_else(|| "Bcode's default".to_owned(), |m| m.label);
        self.toast(Tone::Info, format!("Model: {label}"));
        Update::redraw()
    }

    /// The next reasoning effort the model accepts (after the last, back to
    /// the model's default).
    pub(crate) fn cycle_effort(&mut self) -> Update<Msg> {
        let efforts = self.assistant.model_choice().map_or_default(|m| m.efforts);
        if efforts.is_empty() {
            self.toast(Tone::Info, "This model has no reasoning effort to choose");
            return Update::redraw();
        }
        let next = self.assistant.effort.as_ref().map_or_else(
            || efforts.first().cloned(),
            |e| {
                efforts
                    .iter()
                    .position(|x| x == e)
                    .and_then(|i| efforts.get(i + 1))
                    .cloned()
            },
        );
        self.assistant.effort = next;
        self.remember_model();
        let label = self
            .assistant
            .effort
            .clone()
            .unwrap_or_else(|| "the model's default".to_owned());
        self.toast(Tone::Info, format!("Reasoning effort: {label}"));
        Update::redraw()
    }

    /// In the model picker: use the highlighted model and step its effort,
    /// leaving the picker open.
    pub(crate) fn picker_effort(&mut self) -> Update<Msg> {
        let Some(Modal::Palette {
            mode: PaletteMode::Models,
            items,
            rows,
            ..
        }) = &self.modal
        else {
            return Update::none();
        };
        let Some(PaletteTarget::Model(index)) = items.get(rows.selected).map(|i| i.target.clone())
        else {
            return Update::none();
        };
        let selected = rows.selected;
        if self.assistant.model != index {
            self.assistant.model = index;
            self.assistant.effort = None;
        }
        let update = self.cycle_effort();
        self.refresh_palette();
        if let Some(Modal::Palette { rows, .. }) = self.modal.as_mut() {
            rows.selected = selected;
        }
        update
    }

    /// Write the model and effort to the state file.
    fn remember_model(&mut self) {
        let remembered = Remembered {
            model: self.assistant.model_choice().map(|m| m.id()),
            effort: self.assistant.effort.clone(),
        };
        self.assistant.remembered = remembered.clone();
        if let Some(path) = self.panes.state_file.clone() {
            crate::session::update(&path, |file| file.assistant = remembered);
        }
    }

    /// Models arrived: pick the remembered one again, if it is offered.
    pub(crate) fn restore_model(&mut self) {
        let remembered = self.assistant.remembered.clone();
        self.assistant.model = remembered
            .model
            .as_ref()
            .and_then(|id| self.assistant.models.iter().position(|m| &m.id() == id));
        let efforts = self.assistant.model_choice().map_or_default(|m| m.efforts);
        self.assistant.effort = remembered.effort.filter(|e| efforts.contains(e));
    }

    /// Saved conversations arrived: show them in the open picker.
    pub(crate) fn conversations_arrived(
        &mut self,
        list: Vec<b9s_assistant_models::ConversationSummary>,
    ) -> Update<Msg> {
        self.assistant.conversations = list;
        if matches!(
            self.modal,
            Some(Modal::Palette {
                mode: PaletteMode::Conversations,
                ..
            })
        ) {
            let selected = match &self.modal {
                Some(Modal::Palette { rows, .. }) => rows.selected,
                _ => 0,
            };
            self.refresh_palette();
            if let Some(Modal::Palette { rows, items, .. }) = self.modal.as_mut() {
                rows.selected = selected.min(items.len().saturating_sub(1));
            }
        }
        Update::redraw()
    }

    /// Delete the highlighted conversation: the first press asks, the
    /// second deletes.
    pub(crate) fn delete_highlighted_conversation(&mut self) -> Update<Msg> {
        let Some(Modal::Palette {
            mode: PaletteMode::Conversations,
            items,
            rows,
            ..
        }) = &self.modal
        else {
            return Update::none();
        };
        let Some(PaletteTarget::Conversation(id)) =
            items.get(rows.selected).map(|i| i.target.clone())
        else {
            return Update::none();
        };
        let selected = rows.selected;
        if self.assistant.delete_armed.as_deref() == Some(id.as_str()) {
            self.assistant.delete_armed = None;
            self.assistant.conversations.retain(|c| c.session_id != id);
            if self
                .assistant
                .transcript
                .as_ref()
                .is_some_and(|t| t.session_id == id)
            {
                self.assistant.transcript = None;
            }
            let update = self.assistant_delete(id);
            self.refresh_palette();
            if let Some(Modal::Palette { rows, items, .. }) = self.modal.as_mut() {
                rows.selected = selected.min(items.len().saturating_sub(1));
            }
            return update;
        }
        self.assistant.delete_armed = Some(id);
        self.refresh_palette();
        if let Some(Modal::Palette { rows, .. }) = self.modal.as_mut() {
            rows.selected = selected;
        }
        Update::redraw()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prices_read_naturally() {
        let mut m = ModelChoice {
            provider: "p".to_owned(),
            model: "m".to_owned(),
            label: "M".to_owned(),
            efforts: Vec::new(),
            input_usd_per_million: Some(3.0),
            output_usd_per_million: Some(15.0),
        };
        assert_eq!(price(&m).as_deref(), Some("$3/$15 per M"));
        m.input_usd_per_million = Some(0.25);
        assert_eq!(price(&m).as_deref(), Some("$0.25/$15 per M"));
        m.input_usd_per_million = None;
        assert_eq!(price(&m), None);
    }
}
