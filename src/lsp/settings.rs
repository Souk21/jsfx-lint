//! Settings of the editor that choose what is shown. Everything is on by default. The severity of the lints is in `config.rs`.

use std::collections::BTreeSet;

use serde_json::Value;

/// Hints at the same position are shown in this order
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HintKind {
    /// Value of the variables that never change
    Constants,
    Sliders,
    Pins,
    MagicNumbers,
    ParameterNames,
    BlockEnds,
}

impl HintKind {
    const ALL: [Self; 6] = [
        Self::Constants,
        Self::Sliders,
        Self::Pins,
        Self::MagicNumbers,
        Self::ParameterNames,
        Self::BlockEnds,
    ];

    /// Name of the setting
    const fn name(self) -> &'static str {
        match self {
            Self::Constants => "constants",
            Self::Sliders => "sliders",
            Self::Pins => "pins",
            Self::MagicNumbers => "magicNumbers",
            Self::ParameterNames => "parameterNames",
            Self::BlockEnds => "blockEnds",
        }
    }
}

/// Which inlay hints are shown
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct HintSettings {
    disabled: BTreeSet<HintKind>,
}

impl HintSettings {
    /// `settings` is an object with a boolean for each kind
    pub fn new(settings: Option<&Value>) -> Self {
        let mut disabled = BTreeSet::from(HintKind::ALL);
        disabled.retain(|kind| !is_enabled(settings, kind.name()));
        Self { disabled }
    }

    #[cfg(test)]
    pub fn only(kinds: &[HintKind]) -> Self {
        let mut disabled = BTreeSet::from(HintKind::ALL);
        disabled.retain(|kind| !kinds.contains(kind));
        Self { disabled }
    }

    pub fn is_enabled(&self, kind: HintKind) -> bool {
        !self.disabled.contains(&kind)
    }
}

/// What is shown on hover, except the live values
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoverSettings {
    /// The objects that `this` refers to
    pub this_objects: bool,
}

impl HoverSettings {
    pub fn new(settings: Option<&Value>) -> Self {
        Self {
            this_objects: is_enabled(settings, "thisObjects"),
        }
    }
}

/// What is shown above the code
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LensSettings {
    /// The number of references of each function
    pub references: bool,
}

impl LensSettings {
    pub fn new(settings: Option<&Value>) -> Self {
        Self {
            references: is_enabled(settings, "references"),
        }
    }
}

fn is_enabled(settings: Option<&Value>, name: &str) -> bool {
    settings
        .and_then(|settings| settings.get(name)?.as_bool())
        .unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{HintKind, HintSettings, HoverSettings, LensSettings};

    #[test]
    fn enabled_by_default() {
        let all = HintSettings::default();
        for settings in [
            json!(null),
            json!([]),
            json!({"pins": 1, "nope": false}),
            json!({"pins": true}),
        ] {
            assert_eq!(HintSettings::new(Some(&settings)), all);
            assert!(HoverSettings::new(Some(&settings)).this_objects);
            assert!(LensSettings::new(Some(&settings)).references);
        }
        assert_eq!(HintSettings::new(None), all);
        let settings = HintSettings::new(Some(&json!({"pins": false})));
        assert!(!settings.is_enabled(HintKind::Pins));
        assert!(settings.is_enabled(HintKind::Sliders));
    }

    #[test]
    fn vscode_has_all_the_settings() {
        let manifest = include_str!("../../editors/vscode/package.json");
        let manifest: Value = serde_json::from_str(manifest).unwrap();
        let settings = &manifest["contributes"]["configuration"]["properties"];
        let found = settings.as_object().unwrap().iter().filter(|(name, _)| {
            ["inlayHints", "hover", "codeLens"]
                .iter()
                .any(|group| name.starts_with(&format!("jsfx-plus.{group}.")))
        });
        let mut found: Vec<_> = found
            .map(|(name, setting)| {
                assert_eq!(setting["default"], true, "{name}");
                name.clone()
            })
            .collect();
        found.sort();
        let mut expected: Vec<_> = HintKind::ALL
            .iter()
            .map(|kind| format!("jsfx-plus.inlayHints.{}", kind.name()))
            .collect();
        expected.push("jsfx-plus.hover.thisObjects".to_string());
        expected.push("jsfx-plus.codeLens.references".to_string());
        expected.sort();
        assert_eq!(found, expected);
    }
}
