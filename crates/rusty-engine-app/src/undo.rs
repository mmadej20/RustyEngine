//! Undo history of the settings editor.
//!
//! Each step stores only the settings it changed, so undoing it leaves alone everything that
//! was changed elsewhere in the meantime, such as the pill toggled from the tray.

use rusty_engine_core::models::AppConfig;
use serde_json::{Map, Value};

const MAX_STEPS: usize = 100;

/// Not undoable: autostart is a change in Windows itself, and the daemon owns the rest.
const SKIPPED: [&[&str]; 5] = [
    &["startWithWindows"],
    &["startWithWindowsElevated"],
    &["updater"],
    &["pillWidget", "posX"],
    &["pillWidget", "posY"],
];

/// Path of a setting and its previous value (`None`: it did not exist).
type Change = (Vec<String>, Option<Value>);

#[derive(Default)]
pub struct UndoHistory {
    steps: Vec<Vec<Change>>,
    last_gesture: Option<u64>,
}

impl UndoHistory {
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// Changes with the same `gesture`, such as one slider drag or typing in one text field,
    /// become a single step.
    pub fn record(&mut self, before: &AppConfig, after: &AppConfig, gesture: Option<u64>) {
        let (Ok(before), Ok(after)) = (serde_json::to_value(before), serde_json::to_value(after))
        else {
            return;
        };
        let mut changes = Vec::new();
        diff(&mut Vec::new(), &before, &after, &mut changes);
        if changes.is_empty() {
            return;
        }
        let same_gesture = gesture.is_some() && gesture == self.last_gesture;
        self.last_gesture = gesture;
        match self.steps.last_mut() {
            Some(step) if same_gesture => {
                for change in changes {
                    if !step.iter().any(|(path, _)| *path == change.0) {
                        step.push(change);
                    }
                }
            }
            _ => {
                if self.steps.len() == MAX_STEPS {
                    self.steps.remove(0);
                }
                self.steps.push(changes);
            }
        }
    }

    /// Returns `current` with the last step reverted.
    pub fn undo(&mut self, current: &AppConfig) -> Option<AppConfig> {
        self.last_gesture = None;
        let step = self.steps.pop()?;
        let mut value = serde_json::to_value(current).ok()?;
        for (path, old) in step.into_iter().rev() {
            restore(&mut value, &path, old);
        }
        serde_json::from_value(value).ok()
    }
}

fn diff(path: &mut Vec<String>, before: &Value, after: &Value, out: &mut Vec<Change>) {
    if before == after || SKIPPED.iter().any(|s| path.iter().eq(s.iter())) {
        return;
    }
    let (Value::Object(b), Value::Object(a)) = (before, after) else {
        out.push((path.clone(), Some(before.clone())));
        return;
    };
    for (key, old) in b {
        path.push(key.clone());
        diff(path, old, a.get(key).unwrap_or(&Value::Null), out);
        path.pop();
    }
    for key in a.keys().filter(|k| !b.contains_key(*k)) {
        path.push(key.clone());
        out.push((path.clone(), None));
        path.pop();
    }
}

fn restore(root: &mut Value, path: &[String], old: Option<Value>) {
    let Some((key, parents)) = path.split_last() else {
        return;
    };
    let mut node = root;
    for parent in parents {
        if !node.is_object() {
            return;
        }
        node = &mut node[parent];
    }
    if node.is_null() {
        *node = Value::Object(Map::new());
    }
    if let Some(map) = node.as_object_mut() {
        match old {
            Some(value) => map.insert(key.clone(), value),
            None => map.remove(key),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusty_engine_core::config::ConfigPresets;

    fn json(cfg: &AppConfig) -> Value {
        serde_json::to_value(cfg).unwrap()
    }

    #[test]
    fn steps_are_undone_one_by_one_in_reverse_order() {
        let start = ConfigPresets::create_default();
        let mut undo = UndoHistory::default();
        let mut removed = start.clone();
        removed.screens.remove(0);
        undo.record(&start, &removed, Some(1));
        let mut renamed = removed.clone();
        renamed.screens[0].name = "Test".to_string();
        undo.record(&removed, &renamed, Some(2));

        let back = undo.undo(&renamed).unwrap();
        assert_eq!(json(&back), json(&removed));
        let back = undo.undo(&back).unwrap();
        assert_eq!(json(&back), json(&start));
        assert!(undo.is_empty());
        assert!(undo.undo(&back).is_none());
    }

    #[test]
    fn one_gesture_is_one_step() {
        let start = ConfigPresets::create_default();
        let mut undo = UndoHistory::default();
        let mut cur = start.clone();
        for ms in [1100, 1200, 1300] {
            let mut next = cur.clone();
            next.refresh_interval_ms = ms;
            undo.record(&cur, &next, Some(7));
            cur = next;
        }
        assert_eq!(json(&undo.undo(&cur).unwrap()), json(&start));
        assert!(undo.is_empty());
    }

    #[test]
    fn undo_keeps_changes_made_elsewhere_and_autostart() {
        let start = ConfigPresets::create_default();
        let mut undo = UndoHistory::default();
        let mut edited = start.clone();
        edited.pill_widget.opacity = 0.5;
        edited.start_with_windows = !start.start_with_windows;
        undo.record(&start, &edited, None);

        // Meanwhile the pill was switched on and moved from the tray and the desktop.
        edited.pill_widget.enabled = true;
        edited.pill_widget.pos_x = Some(10);
        let back = undo.undo(&edited).unwrap();
        assert_eq!(back.pill_widget.opacity, start.pill_widget.opacity);
        assert!(back.pill_widget.enabled);
        assert_eq!(back.pill_widget.pos_x, Some(10));
        assert_eq!(back.start_with_windows, edited.start_with_windows);
    }

    #[test]
    fn autostart_alone_is_not_a_step_and_added_map_entries_disappear() {
        let start = ConfigPresets::create_default();
        let mut undo = UndoHistory::default();
        let mut cur = start.clone();
        cur.start_with_windows = !start.start_with_windows;
        undo.record(&start, &cur, None);
        assert!(undo.is_empty());

        let mut alias = cur.clone();
        alias
            .peripherals
            .device_aliases
            .insert("mouse".to_string(), "M".to_string());
        undo.record(&cur, &alias, None);
        let back = undo.undo(&alias).unwrap();
        assert!(back.peripherals.device_aliases.is_empty());
    }
}
