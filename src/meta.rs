//! Parser of the metadata. Follows `effectLoadState::load` in the official implementation (`effectload.cpp`).

use std::ops::Range;
use std::rc::Rc;

use crate::iterators::lines_rc::LinesRc;
use crate::{
    IssueKind, MAX_SLIDER_COUNT,
    file::File,
    first_pass::section_kind,
    issue::IssueTracker,
    location::{LineCol, Location},
    options::option_names,
    rcsubstring::RcSubString,
    slider_line::{self, Params, SliderId, SliderShape, SliderValue, parse_number},
};

#[derive(Debug)]
pub enum Meta {
    Desc(RcSubString),
    InPin(RcSubString),
    OutPin(RcSubString),
    /// Without its index
    Filename(RcSubString),
    Option {
        name: RcSubString,
        location: Location,
    },
    Import {
        path: RcSubString,
        location: Location,
    },
    Slider {
        id: RcSubString,
        /// May not be a valid identifier, in which case the code can't access the slider with a variable
        identifier: Option<RcSubString>,
        default_str: RcSubString,
        default: f64,
        min_str: Option<RcSubString>,
        min: f64,
        max_str: Option<RcSubString>,
        max: f64,
        /// Includes the shape and the labels
        step_str: Option<RcSubString>,
        step: f64,
        shape: SliderShape,
        /// The host gets the values without the shape
        no_external_shaping: bool,
        desc: RcSubString,
        /// Never empty
        labels: Option<Vec<RcSubString>>,
        location: Location,
    },
    SliderPath {
        id: RcSubString,
        path: RcSubString,
        default: RcSubString,
        desc: RcSubString,
        location: Location,
    },
    Generic(RcSubString, RcSubString),
}

pub fn parse_metas(source: &RcSubString, file: &Rc<File>, issues: &mut IssueTracker) -> Vec<Meta> {
    let mut parser = MetaParser {
        metas: Vec::new(),
        filename_count: 0,
        issues,
    };
    let mut is_in_section = false;
    for (line_idx, (line, _)) in LinesRc::new(source).enumerate() {
        if line.starts_with('@') {
            // Metadata can continue after an unknown section
            is_in_section = section_kind(&line).is_some();
        } else if !is_in_section {
            let location = Location {
                section: None,
                file: file.clone(),
                line_col: LineCol {
                    start_line: line_idx,
                    end_line: line_idx,
                    start_column: 1,
                    end_column: line.len() + 1,
                },
            };
            parser.parse_line(&line, location);
        }
    }
    parser.remove_ignored_sliders();
    parser.metas
}

struct MetaParser<'a> {
    metas: Vec<Meta>,
    /// Number of valid `filename:` lines
    filename_count: usize,
    issues: &'a mut IssueTracker,
}

impl MetaParser<'_> {
    /// `location` is the one of the line
    fn parse_line(&mut self, line: &RcSubString, location: Location) {
        if let Some(id) = slider_line::parse_id(line) {
            self.parse_slider(line, id, location);
        } else if let Some(name) = line.strip_prefix("in_pin:") {
            // Each pin is a channel, even without a name
            self.metas.push(Meta::InPin(skip_spaces(&name)));
        } else if let Some(name) = line.strip_prefix("out_pin:") {
            self.metas.push(Meta::OutPin(skip_spaces(&name)));
        } else if let Some(path) = line
            .strip_prefix("import")
            .filter(|path| path.is_empty() || path.starts_with([' ', '\t']))
        {
            self.parse_import(&path, location);
        } else if let Some(desc) = line.strip_prefix("desc:") {
            self.metas.push(Meta::Desc(skip_spaces(&desc)));
        } else if let Some(options) = line.strip_prefix("options:") {
            let start = line.len() - options.len();
            for range in option_names(&options) {
                let mut location = location.clone();
                location.line_col.start_column = start + range.start + 1;
                location.line_col.end_column = start + range.end + 1;
                let name = options.substr(range);
                self.metas.push(Meta::Option { name, location });
            }
        } else if let Some(value) = line.strip_prefix("filename:") {
            self.parse_filename(&value, &location);
        } else if let Some((name, _)) = line.split_once(':')
            && !name.is_empty()
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            let value = line.substr(name.len() + ":".len()..);
            self.metas
                .push(Meta::Generic(line.substr(..name.len()), value));
        }
    }

    /// Sliders don't exist without a description. Only known at the end, as several lines can define the same slider.
    fn remove_ignored_sliders(&mut self) {
        self.metas.retain(|meta| {
            let (Meta::Slider {
                id, desc, location, ..
            }
            | Meta::SliderPath {
                id, desc, location, ..
            }) = meta
            else {
                return true;
            };
            if desc.is_empty() {
                self.issues.add(
                    IssueKind::SliderWithoutDescription,
                    location,
                    format!("slider{id} has no description, so it is ignored: there is no parameter, and its variable is not set to the default value. To only hide it, start its description with '-'."),
                );
            }
            !desc.is_empty()
        });
    }

    fn parse_import(&mut self, path: &RcSubString, location: Location) {
        // A tab before the path is part of the path (so the file won't be found)
        let path = skip_spaces(path);
        let path = path.substr(..path.trim_end_matches([' ', '\t']).len());
        if path.is_empty() {
            self.issues.add(
                IssueKind::ImportNotFound,
                &location,
                "Import without a filename".into(),
            );
            return;
        }
        self.metas.push(Meta::Import { path, location });
    }

    /// Parses `index,filename`
    fn parse_filename(&mut self, value: &RcSubString, location: &Location) {
        let index_len = value.bytes().take_while(u8::is_ascii_digit).count();
        let index = value.substr(..index_len);
        let comma = value.find(',');
        let problem = if index.is_empty() {
            Some("The index of the file is missing, the line is ignored".to_string())
        } else if comma.is_none() {
            Some("The name of the file is missing, the line is ignored".to_string())
        } else if index.parse() != Ok(self.filename_count) {
            Some(format!(
                "This file is out of sequence: its index is {}, not {index}",
                self.filename_count
            ))
        } else {
            None
        };
        if let Some(problem) = problem {
            self.issues.add(
                IssueKind::MalformedFilename,
                location,
                format!("{problem}. Expected `filename:index,name`"),
            );
        }
        if let Some(comma) = comma.filter(|_| !index.is_empty()) {
            self.filename_count += 1;
            let name = value.substr(comma + ",".len()..);
            self.metas.push(Meta::Filename(name));
        }
    }

    fn parse_slider(&mut self, line: &RcSubString, id: SliderId, location: Location) {
        let id = match id {
            SliderId::Valid(id) => id,
            SliderId::OverMax(id) => {
                let id = line.substr(id);
                self.issues.add(
                    IssueKind::SliderOverMaxId,
                    &location,
                    format!("Max slider id is {MAX_SLIDER_COUNT}, got slider{id}"),
                );
                return;
            }
            SliderId::LeadingZero(id) => {
                let id = line.substr(id);
                self.issues.add(
                    IssueKind::SliderParser,
                    &location,
                    format!("Slider ids can't start with 0, slider{id} is ignored"),
                );
                return;
            }
        };
        let value_start = id.end + ":".len();
        let id = line.substr(id);
        // Another line with the same id only replaces what it contains
        let previous = self
            .metas
            .iter()
            .position(|meta| {
                matches!(meta, Meta::Slider { id: other, .. } | Meta::SliderPath { id: other, .. } if *other == id)
            })
            .map(|idx| self.metas.remove(idx));

        let slider = match slider_line::parse_value(line, value_start) {
            SliderValue::Path {
                path,
                default,
                description,
            } => Some(Meta::SliderPath {
                id,
                path: line.substr(path),
                default: line.substr(default),
                desc: line.substr(description),
                location,
            }),
            SliderValue::IncompletePath => {
                self.add_syntax_issue(&location);
                previous
            }
            SliderValue::Params(params) => {
                // An empty value is probably being typed
                if params.description.is_none() && value_start < line.len() {
                    self.add_syntax_issue(&location);
                }
                self.parse_slider_params(line, id, params, previous, location)
            }
        };
        self.metas.extend(slider);
    }

    /// Returns `None` if the slider has no description, not even an empty one
    fn parse_slider_params(
        &mut self,
        line: &RcSubString,
        id: RcSubString,
        params: Params,
        previous: Option<Meta>,
        location: Location,
    ) -> Option<Meta> {
        let new_desc = params.description.map(|desc| line.substr(desc));
        let (mut identifier, mut labels) = (None, Vec::new());
        let (mut min_str, mut max_str, mut step_str) = (None, None, None);
        let (mut min, mut max, mut step) = (0.0, 0.0, 0.0);
        let (mut shape, mut no_external_shaping) = (SliderShape::Linear, false);
        let mut previous_desc = None;
        match previous {
            // It's still a file slider
            Some(Meta::SliderPath {
                id,
                path,
                default,
                desc,
                ..
            }) => {
                return Some(Meta::SliderPath {
                    id,
                    path,
                    default,
                    desc: new_desc.unwrap_or(desc),
                    location,
                });
            }
            Some(Meta::Slider {
                identifier: old_identifier,
                min_str: old_min_str,
                min: old_min,
                max_str: old_max_str,
                max: old_max,
                step_str: old_step_str,
                step: old_step,
                shape: old_shape,
                no_external_shaping: old_no_external_shaping,
                desc,
                labels: old_labels,
                ..
            }) => {
                identifier = old_identifier;
                (min_str, max_str, step_str) = (old_min_str, old_max_str, old_step_str);
                (min, max, step) = (old_min, old_max, old_step);
                (shape, no_external_shaping) = (old_shape, old_no_external_shaping);
                labels = old_labels.unwrap_or_default();
                previous_desc = Some(desc);
            }
            _ => {}
        }
        let desc = new_desc.or(previous_desc)?;

        if let Some(new) = params.identifier {
            let new = line.substr(new);
            self.check_identifier(&new, &location);
            // Uses the `sliderN` variable if it's empty
            if !new.is_empty() {
                identifier = Some(new);
            }
        }
        let default = self.parse_slider_number(line, &params.default, "default", &location);
        if let Some(range) = params.min {
            let text = line.substr(range.clone()).trim();
            // `<>` is allowed
            if text.is_empty() && params.max.is_none() {
                (min_str, min) = (None, 0.0);
            } else {
                min_str = Some(text);
                min = self.parse_slider_number(line, &range, "minimum", &location);
            }
        }
        if let Some(range) = params.max {
            max = self.parse_slider_number(line, &range, "maximum", &location);
            max_str = Some(line.substr(range).trim());
        }
        if let Some(range) = params.step {
            // It's legal to only have a shape or labels, and not a step
            step = if params.shape.is_none() && params.labels.is_empty() {
                self.parse_slider_number(line, &range, "step", &location)
            } else {
                parse_number(&line.substr(range.clone())).unwrap_or(0.0)
            };
            step_str = Some(line.substr(range).trim());
        }
        shape = params.shape.unwrap_or(shape);
        no_external_shaping |= params.no_external_shaping;
        labels.extend(params.labels.into_iter().map(|label| line.substr(label)));

        Some(Meta::Slider {
            id,
            identifier,
            default_str: line.substr(params.default).trim(),
            default,
            min_str,
            min,
            max_str,
            max,
            step_str,
            step,
            shape,
            no_external_shaping,
            desc,
            labels: (!labels.is_empty()).then_some(labels),
            location,
        })
    }

    fn parse_slider_number(
        &mut self,
        line: &RcSubString,
        range: &Range<usize>,
        word: &'static str,
        location: &Location,
    ) -> f64 {
        let text = line.substr(range.clone());
        parse_number(&text).unwrap_or_else(|| {
            self.issues.add(
                IssueKind::SliderParser,
                location,
                format!(
                    "expected a number for slider {word}, found: '{}'. The {word} for this slider will be 0.",
                    text.trim()
                ),
            );
            0.0
        })
    }

    fn check_identifier(&mut self, identifier: &RcSubString, location: &Location) {
        let is_word = |name: &str| {
            name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.'))
        };
        let trimmed = identifier.trim_end();
        let text = if identifier.is_empty() {
            "Empty identifier".into()
        } else if is_word(identifier) {
            return;
        } else if is_word(trimmed) {
            format!(
                "The spaces after '{trimmed}' are part of the identifier, so this variable is not bound to the slider"
            )
        } else {
            format!("'{identifier}' is not a valid EEL2 identifier")
        };
        self.issues
            .add(IssueKind::SliderInvalidIdentifier, location, text);
    }

    fn add_syntax_issue(&mut self, location: &Location) {
        self.issues.add(
            IssueKind::SliderParser,
            location,
            "Invalid slider syntax".into(),
        );
    }
}

/// Only skips spaces, not tabs
fn skip_spaces(text: &RcSubString) -> RcSubString {
    text.substr(text.len() - text.trim_start_matches(' ').len()..)
}

#[cfg(test)]
mod tests {
    use crate::issue::IssueTracker;
    use crate::slider_line::SliderShape;
    use crate::*;

    #[test]
    fn basic() {
        let source = "slider1:foo=1.5<1, 10, 2>Bar";
        let (program, _) = File::lint_with_default_config(source);
        let Meta::Slider {
            id,
            identifier,
            min,
            min_str,
            max,
            max_str,
            default,
            default_str,
            step,
            step_str,
            desc,
            labels,
            ..
        } = &program.metas[0]
        else {
            panic!("Expected a slider");
        };
        assert_eq!(id.as_str(), "1");
        assert_eq!(identifier.as_ref().map(RcSubString::as_str), Some("foo"));
        assert_eq!(default_str.as_str(), "1.5");
        assert_eq!(min_str.as_ref().unwrap().as_str(), "1");
        assert_eq!(max_str.as_ref().unwrap().as_str(), "10");
        assert_eq!(step_str.as_ref().unwrap().as_str(), "2");
        assert_eq!(desc.as_str(), "Bar");
        assert!(approx(*default, 1.5));
        assert!(approx(*min, 1.0));
        assert!(approx(*max, 10.0));
        assert!(approx(*step, 2.0));
        assert!(labels.is_none());
    }
    #[test]
    fn whitespace() {
        let source = "slider2:   hello=0<0,1,1>S";
        let (program, _) = File::lint_with_default_config(source);
        let Meta::Slider {
            id,
            identifier,
            min,
            min_str,
            max,
            max_str,
            default,
            default_str,
            step,
            step_str,
            desc,
            labels,
            ..
        } = &program.metas[0]
        else {
            panic!("Expected a slider");
        };
        assert_eq!(id.as_str(), "2");
        assert_eq!(identifier.as_ref().map(RcSubString::as_str), Some("hello"));
        assert_eq!(default_str.as_str(), "0");
        assert_eq!(min_str.as_ref().unwrap().as_str(), "0");
        assert_eq!(max_str.as_ref().unwrap().as_str(), "1");
        assert_eq!(step_str.as_ref().unwrap().as_str(), "1");
        assert_eq!(desc.as_str(), "S");
        assert!(approx(*default, 0.0));
        assert!(approx(*min, 0.0));
        assert!(approx(*max, 1.0));
        assert!(approx(*step, 1.0));
        assert!(labels.is_none());
    }
    #[test]
    fn extra_chars() {
        let source = "slider13:2<1.1.2,10,0>min is 1.1";
        let (program, _) = File::lint_with_default_config(source);
        let Meta::Slider {
            id,
            identifier,
            min,
            min_str,
            max,
            max_str,
            default,
            default_str,
            step,
            step_str,
            desc,
            labels,
            ..
        } = &program.metas[0]
        else {
            panic!("Expected a slider");
        };
        assert_eq!(id.as_str(), "13");
        assert!(identifier.is_none());
        assert_eq!(default_str.as_str(), "2");
        assert_eq!(min_str.as_ref().unwrap().as_str(), "1.1.2");
        assert_eq!(max_str.as_ref().unwrap().as_str(), "10");
        assert_eq!(step_str.as_ref().unwrap().as_str(), "0");
        assert_eq!(desc.as_str(), "min is 1.1");
        assert!(approx(*default, 2.0));
        assert!(approx(*min, 1.1));
        assert!(approx(*max, 10.0));
        assert!(approx(*step, 0.0));
        assert!(labels.is_none());
    }
    #[test]
    fn notation() {
        let source = "slider14:2<0,1.12e3,0>max is 1120";
        let (program, _) = File::lint_with_default_config(source);
        let Meta::Slider {
            id,
            identifier,
            min,
            min_str,
            max,
            max_str,
            default,
            default_str,
            step,
            step_str,
            desc,
            labels,
            ..
        } = &program.metas[0]
        else {
            panic!("Expected a slider");
        };
        assert_eq!(id.as_str(), "14");
        assert!(identifier.is_none());
        assert_eq!(default_str.as_str(), "2");
        assert_eq!(min_str.as_ref().unwrap().as_str(), "0");
        assert_eq!(max_str.as_ref().unwrap().as_str(), "1.12e3");
        assert_eq!(step_str.as_ref().unwrap().as_str(), "0");
        assert_eq!(desc.as_str(), "max is 1120");
        assert!(approx(*default, 2.0));
        assert!(approx(*min, 0.0));
        assert!(approx(*max, 1120.0));
        assert!(approx(*step, 0.0));
        assert!(labels.is_none());
    }
    #[test]
    fn infinity() {
        let source = "slider19:inf<.1,10,0>default is infinity";
        let (program, _) = File::lint_with_default_config(source);
        let Meta::Slider {
            id,
            identifier,
            min,
            min_str,
            max,
            max_str,
            default,
            default_str,
            step,
            step_str,
            desc,
            labels,
            ..
        } = &program.metas[0]
        else {
            panic!("Expected a slider");
        };
        assert_eq!(id.as_str(), "19");
        assert!(identifier.is_none());
        assert_eq!(default_str.as_str(), "inf");
        assert_eq!(min_str.as_ref().unwrap().as_str(), ".1");
        assert_eq!(max_str.as_ref().unwrap().as_str(), "10");
        assert_eq!(step_str.as_ref().unwrap().as_str(), "0");
        assert_eq!(desc.as_str(), "default is infinity");
        assert!(default.is_infinite());
        assert!(approx(*min, 0.1));
        assert!(approx(*max, 10.0));
        assert!(approx(*step, 0.0));
        assert!(labels.is_none());
    }
    #[test]
    fn labels() {
        let source = "slider24:0<1,10,3éäì   {On, Off}>Hi";
        let (program, _) = File::lint_with_default_config(source);
        let Meta::Slider {
            id,
            identifier,
            min,
            min_str,
            max,
            max_str,
            default,
            default_str,
            step,
            step_str,
            desc,
            labels,
            ..
        } = &program.metas[0]
        else {
            panic!("Expected a slider");
        };
        assert_eq!(id.as_str(), "24");
        assert!(identifier.is_none());
        assert_eq!(default_str.as_str(), "0");
        assert_eq!(min_str.as_ref().unwrap().as_str(), "1");
        assert_eq!(max_str.as_ref().unwrap().as_str(), "10");
        assert_eq!(step_str.as_ref().unwrap().as_str(), "3éäì   {On, Off}");
        assert_eq!(desc.as_str(), "Hi");
        assert!(approx(*default, 0.0));
        assert!(approx(*min, 1.0));
        assert!(approx(*max, 10.0));
        assert!(approx(*step, 3.0));
        let Some(labels) = labels else {
            panic!("Expected labels");
        };
        assert_eq!(labels.len(), 2);
        assert_eq!(labels[0].as_str(), "On");
        assert_eq!(labels[1].as_str(), " Off");
    }

    #[test]
    fn two_params() {
        let source = "slider24:foo=0<0,1>hey";
        let (program, _) = File::lint_with_default_config(source);
        let Meta::Slider {
            id,
            identifier,
            min_str,
            max_str,
            default_str,
            step,
            step_str,
            desc,
            labels,
            ..
        } = &program.metas[0]
        else {
            panic!("Expected a slider");
        };
        assert_eq!(id.as_str(), "24");
        assert!(matches!(identifier, Some(identifier) if identifier.as_str() == "foo"));
        assert_eq!(default_str.as_str(), "0");
        assert_eq!(min_str.as_ref().unwrap().as_str(), "0");
        assert_eq!(max_str.as_ref().unwrap().as_str(), "1");
        assert_eq!(step_str, &None);
        assert_eq!(desc.as_str(), "hey");
        assert!(approx(*step, 0.0));
        assert!(labels.is_none());
    }

    #[test]
    fn one_param() {
        let source = "slider24:foo=0<0>hey";
        let (program, _) = File::lint_with_default_config(source);
        let Meta::Slider {
            id,
            identifier,
            min_str,
            max,
            max_str,
            default_str,
            step,
            step_str,
            desc,
            labels,
            ..
        } = &program.metas[0]
        else {
            panic!("Expected a slider");
        };
        assert_eq!(id.as_str(), "24");
        assert!(matches!(identifier, Some(identifier) if identifier.as_str() == "foo"));
        assert_eq!(default_str.as_str(), "0");
        assert_eq!(min_str.as_ref().unwrap().as_str(), "0");
        assert_eq!(max_str, &None);
        assert_eq!(step_str, &None);
        assert_eq!(desc.as_str(), "hey");
        assert!(approx(*step, 0.0));
        assert!(approx(*max, 0.0));
        assert!(labels.is_none());
    }
    #[test]
    fn zero_param() {
        let source = "slider24:foo=0<>hey";
        let (program, _) = File::lint_with_default_config(source);
        let Meta::Slider {
            id,
            identifier,
            min,
            min_str,
            max,
            max_str,
            default_str,
            step,
            step_str,
            desc,
            labels,
            ..
        } = &program.metas[0]
        else {
            panic!("Expected a slider");
        };
        assert_eq!(id.as_str(), "24");
        assert!(matches!(identifier, Some(identifier) if identifier.as_str() == "foo"));
        assert_eq!(default_str.as_str(), "0");
        assert_eq!(min_str, &None);
        assert_eq!(max_str, &None);
        assert_eq!(step_str, &None);
        assert_eq!(desc.as_str(), "hey");
        assert!(approx(*step, 0.0));
        assert!(approx(*max, 0.0));
        assert!(approx(*min, 0.0));
        assert!(labels.is_none());
    }
    #[test]
    fn no_closing_labels() {
        let source = "slider8:cfg_alert=0<0,3,1{off,yellow,red,yellow + red>-LUFS alerts";
        let (program, _) = File::lint_with_default_config(source);
        let Meta::Slider {
            id,
            identifier,
            min_str,
            max_str,
            default_str,
            step_str,
            desc,
            labels,
            ..
        } = &program.metas[0]
        else {
            panic!("Expected a slider");
        };
        assert_eq!(id.as_str(), "8");
        assert!(matches!(identifier, Some(identifier) if identifier.as_str() == "cfg_alert"));
        assert_eq!(default_str.as_str(), "0");
        assert_eq!(min_str.as_ref().unwrap().as_str(), "0");
        assert_eq!(max_str.as_ref().unwrap().as_str(), "3");
        assert_eq!(
            step_str.as_ref().unwrap().as_str(),
            "1{off,yellow,red,yellow + red"
        );
        assert_eq!(desc.as_str(), "-LUFS alerts");
        let Some(labels) = labels else {
            panic!("Expected labels")
        };
        assert_eq!(labels.len(), 4);
        assert_eq!(labels[0].as_str(), "off");
        assert_eq!(labels[1].as_str(), "yellow");
        assert_eq!(labels[2].as_str(), "red");
        assert_eq!(labels[3].as_str(), "yellow + red");
    }
    #[test]
    fn path() {
        let source = "slider1:/some_path:default_value:slider description";
        let (program, _) = File::lint_with_default_config(source);
        let Meta::SliderPath {
            id,
            default,
            desc,
            path,
            ..
        } = &program.metas[0]
        else {
            panic!("Expected a slider");
        };
        assert_eq!(id.as_str(), "1");
        assert_eq!(desc.as_str(), "slider description");
        assert_eq!(default.as_str(), "default_value");
        assert_eq!(path.as_str(), "/some_path");
    }

    #[test]
    fn incomplete() {
        let source = "slider24:0<1,10,1";
        let (program, issues) = File::lint_with_default_config(source);
        assert!(program.metas.is_empty());
        assert!(issues.has(&IssueKind::SliderParser));
    }

    #[test]
    fn incomplete2() {
        let source = "slider24:";
        let (program, _) = File::lint_with_default_config(source);
        assert!(program.metas.is_empty());
    }

    #[test]
    fn empty_identifier() {
        let source = "slider24:=0<1,10,1>Yo";
        let (program, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::SliderInvalidIdentifier));
        assert_eq!(program.metas.len(), 1);
    }

    #[test]
    fn invalid_identifier() {
        let source = "slider24:hello world=0<1,10,1>Yo";
        let (program, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::SliderInvalidIdentifier));
        assert_eq!(program.metas.len(), 1);
    }
    #[test]
    fn without_step() {
        let source = "slider1:0<0,11,{1,1.5,2,2.5,3,4>Interval A";
        let (program, issues) = File::lint_with_default_config(source);
        let Meta::Slider {
            id,
            identifier,
            min_str,
            max_str,
            default_str,
            step_str,
            desc,
            labels,
            ..
        } = &program.metas[0]
        else {
            panic!("Expected a slider");
        };
        assert!(!issues.has(&IssueKind::SliderParser));
        assert_eq!(id.as_str(), "1");
        assert!(identifier.is_none());
        assert_eq!(default_str.as_str(), "0");
        assert_eq!(min_str.as_ref().unwrap().as_str(), "0");
        assert_eq!(max_str.as_ref().unwrap().as_str(), "11");
        assert_eq!(step_str.as_ref().unwrap().as_str(), "{1,1.5,2,2.5,3,4");
        assert_eq!(desc.as_str(), "Interval A");
        let Some(labels) = labels else {
            panic!("Expected labels");
        };
        assert_eq!(labels.len(), 6);
        assert_eq!(labels[0].as_str(), "1");
        assert_eq!(labels[1].as_str(), "1.5");
        assert_eq!(labels[2].as_str(), "2");
        assert_eq!(labels[3].as_str(), "2.5");
        assert_eq!(labels[4].as_str(), "3");
        assert_eq!(labels[5].as_str(), "4");
    }

    #[test]
    fn no_braces() {
        let source = "slider1:0,Sample Rate";
        let (program, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::SliderParser));
        let Meta::Slider {
            id,
            identifier,
            default_str,
            desc,
            min,
            max,
            default,
            step,
            ..
        } = &program.metas[0]
        else {
            panic!("Expected a slider");
        };
        assert!(!issues.has(&IssueKind::SliderParser));
        assert_eq!(id.as_str(), "1");
        assert!(identifier.is_none());
        assert_eq!(default_str.as_str(), "0");
        assert_eq!(default, &0f64);
        assert_eq!(min, &0f64);
        assert_eq!(max, &0f64);
        assert_eq!(step, &0f64);
        assert_eq!(desc.as_str(), "Sample Rate");
    }

    #[track_caller]
    fn slider(source: &str) -> (Meta, IssueTracker) {
        let (mut program, issues) = File::lint_with_default_config(source);
        assert_eq!(program.metas.len(), 1, "{source}");
        (program.metas.remove(0), issues)
    }

    #[test]
    fn bracketless_slider_with_identifier() {
        let (meta, issues) = slider("SLIDER1: foo=2,, Rate, Hz");
        assert!(!issues.has(&IssueKind::SliderParser));
        assert!(matches!(
            meta,
            Meta::Slider { identifier: Some(identifier), default, desc, .. }
                if identifier.as_str() == "foo" && approx(default, 2.0) && desc.as_str() == "Rate, Hz"
        ));
    }

    #[test]
    fn space_before_equal() {
        let source = "slider1:foo =0<0,1,1>Foo\n@init\nfoo = 1;\n";
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::SliderInvalidIdentifier));
        assert!(issues.has(&IssueKind::UnusedSlider));
    }

    #[test]
    fn empty_identifier_uses_slider_n() {
        let source = "slider1:=0<0,1,1>Foo\n@init\nslider1 = 1;\n";
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::ShadowedSliderN));
        assert!(!issues.has(&IssueKind::UnusedSlider));
    }

    #[test]
    fn empty_labels() {
        for (labels, count) in [("a,,b,", 2), ("", 0), (",", 0)] {
            let (meta, _) = slider(&format!("slider1:0<0,1,1{{{labels}}}>Foo"));
            let Meta::Slider { labels: found, .. } = meta else {
                panic!("Expected a slider");
            };
            assert_eq!(found.map_or(0, |labels| labels.len()), count, "{labels}");
        }
    }

    #[test]
    fn slider_without_description() {
        for source in [
            "slider1:foo=0<0,1,1>",
            "slider1:0<0,1,1> , ",
            "slider1:0,",
            "slider1:/a:b:",
            "slider1:0<0,1,1>Foo\nslider1:0<0,1,1>",
        ] {
            let (program, issues) = File::lint_with_default_config(source);
            assert!(program.metas.is_empty(), "{source}");
            assert_eq!(issues.count(&IssueKind::SliderWithoutDescription), 1);
            assert!(!issues.has(&IssueKind::UnusedSlider), "{source}");
        }
        // `-` hides the slider, and the description can come from another line
        for source in ["slider1:0<0,1,1>-", "slider1:0<0,1,1>\nslider1:0<0,1,1>Foo"] {
            let (_, issues) = slider(source);
            assert!(!issues.has(&IssueKind::SliderWithoutDescription));
        }
    }

    #[test]
    fn slider_without_description_is_not_bound() {
        let source = "slider1:foo=0<0,1,1>\nslider2:0<0,1,1>\n@init\nfoo = 2;\nslider2 = 2;\n";
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::SliderOutOfRange));
        assert_eq!(issues.count(&IssueKind::UnknownSlider), 1);
    }

    #[test]
    fn duplicate_slider() {
        let (meta, _) = slider("slider1:foo=1<2,3,4{a}>Foo\nslider1:5<6>Bar");
        let Meta::Slider {
            identifier,
            default,
            min,
            max,
            step,
            labels,
            desc,
            location,
            ..
        } = meta
        else {
            panic!("Expected a slider");
        };
        assert_eq!(identifier.as_deref(), Some("foo"));
        assert!(approx(default, 5.0) && approx(min, 6.0) && approx(max, 3.0) && approx(step, 4.0));
        assert_eq!(labels.map(|labels| labels.len()), Some(1));
        assert_eq!(desc.as_str(), "Bar");
        assert_eq!(location.line_col.start_line, 1);

        // Labels are added to the previous ones
        let (meta, _) = slider("slider1:0<0,1,1{a,b}>Foo\nslider1:0<0,1,1{c}>Foo");
        assert!(matches!(meta, Meta::Slider { labels: Some(labels), .. } if labels.len() == 3));
        // Incomplete lines keep the description
        let (meta, _) = slider("slider1:0<0,1,1>Foo\nslider1:2");
        assert!(matches!(
            meta,
            Meta::Slider { default, desc, .. } if approx(default, 2.0) && desc.as_str() == "Foo"
        ));
        // Sliders with a path keep it
        let (meta, _) = slider("slider1:/a:b:c\nslider1:0<0,1,1>Foo\nslider1:/");
        assert!(matches!(
            meta,
            Meta::SliderPath { path, desc, .. } if path.as_str() == "/a" && desc.as_str() == "Foo"
        ));
    }

    #[test]
    fn shape_without_step() {
        let (meta, issues) = slider("slider1:100<20,20000,:log!=1000>Frequency");
        assert!(!issues.has(&IssueKind::SliderParser));
        assert!(matches!(
            meta,
            Meta::Slider { shape: SliderShape::LogMiddle(middle), no_external_shaping: true, .. }
                if approx(middle, 1000.0)
        ));
    }

    #[test]
    fn invalid_ids() {
        for (id, kind) in [
            ("0", IssueKind::SliderParser),
            ("01", IssueKind::SliderParser),
            ("257", IssueKind::SliderOverMaxId),
        ] {
            let source = format!("slider{id}:0<0,1,1>Foo");
            let (program, issues) = File::lint_with_default_config(&source);
            assert!(program.metas.is_empty(), "{id}");
            assert!(issues.has(&kind), "{id}");
        }
    }

    #[test]
    fn space_before_path() {
        let (program, issues) = File::lint_with_default_config("slider1: /a:b:c");
        assert!(program.metas.is_empty());
        assert!(issues.has(&IssueKind::SliderParser));
    }

    #[test]
    fn spaces_before_value() {
        let source = "desc:  a \nin_pin:  b\nout_pin:\tc";
        let (program, _) = File::lint_with_default_config(source);
        assert!(matches!(
            program.metas.as_slice(),
            [Meta::Desc(desc), Meta::InPin(input), Meta::OutPin(output)]
                if desc.as_str() == "a " && input.as_str() == "b" && output.as_str() == "\tc"
        ));
    }

    #[test]
    fn filenames() {
        let check = |source: &str, names: &[&str], issue_count: usize| {
            let (program, issues) = File::lint_with_default_config(source);
            let found: Vec<_> = program
                .metas
                .iter()
                .map(|meta| match meta {
                    Meta::Filename(name) => name.as_str(),
                    _ => panic!("Expected a filename"),
                })
                .collect();
            assert_eq!(found, names, "{source}");
            let count = issues.count(&IssueKind::MalformedFilename);
            assert_eq!(count, issue_count, "{source}");
        };
        check(
            "filename:0,a.wav\nfilename:1,b,c.wav",
            &["a.wav", "b,c.wav"],
            0,
        );
        check("filename:1,a.wav\nfilename:1,b.wav", &["a.wav", "b.wav"], 1);
        check("filename:a.wav", &[], 1);
        check("filename: 0,a.wav", &[], 1);
        check("filename:0\nfilename:0,a.wav", &["a.wav"], 1);
    }

    #[test]
    fn import_without_filename() {
        for source in ["import", "import  \t"] {
            let (program, issues) = File::lint_with_default_config(source);
            assert!(program.metas.is_empty());
            assert!(issues.has(&IssueKind::ImportNotFound));
        }
        let (_, issues) = File::lint_with_default_config("important");
        assert!(!issues.has(&IssueKind::ImportNotFound));
    }

    #[test]
    fn metas_after_sections() {
        let (program, _) = File::lint_with_default_config("@init\nx;\ndesc:a\n");
        assert!(program.metas.is_empty());
        let (program, _) = File::lint_with_default_config("@init\nx;\n@unknown\ndesc:a\n");
        assert_eq!(program.metas.len(), 1);
    }

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < f64::EPSILON
    }
}
