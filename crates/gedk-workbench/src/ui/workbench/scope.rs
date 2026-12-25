//! What a chat message is about: the whole app, or some of its views.
//!
//! The scope travels as the first line of the message, because a follow-up carries no other
//! context and the thread is the only place it survives a restart. The chat reads it back to tag
//! each message and never shows the line itself. `template::VIEW_RAIL` tells agents the same
//! format, and how to end a reply with `Option:` lines.

use super::protocol::MapCells;
use crate::workbench::project::AppPlan;

/// The part of an app a message is about.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub(super) enum Scope {
    /// Any view may change.
    #[default]
    App,
    /// Only these views, by id.
    Views(Vec<String>),
}

const WHOLE_APP: &str = "[Editing the whole app]";

impl Scope {
    pub fn view(id: &str) -> Self {
        Self::Views(vec![id.to_owned()])
    }

    /// Returns the views that may change, by id, or nothing for the whole app.
    pub fn views(&self) -> &[String] {
        match self {
            Self::App => &[],
            Self::Views(ids) => ids,
        }
    }

    /// Returns whether a change under this scope may land in `view`.
    pub fn covers(&self, view: &str) -> bool {
        match self {
            Self::App => true,
            Self::Views(ids) => ids.iter().any(|id| id == view),
        }
    }

    /// Returns the lines that go before a message about this part of `plan`.
    pub fn preamble(&self, plan: &AppPlan) -> String {
        let Self::Views(ids) = self else {
            return WHOLE_APP.to_owned();
        };
        let (noun, only) = if ids.len() == 1 {
            ("view", "this view")
        } else {
            ("views", "these views")
        };
        format!(
            "[Editing {noun} {}: {}]\nChange only {only}. If another view would change too, ask \
             first which views to change, as AGENTS.md describes under \"Messages about one view\".",
            ids.join(", "),
            self.titles(plan).join(", "),
        )
    }

    /// Splits a sent message into its scope and what the person typed. A message without a scope
    /// line, such as the brief, gives `None`.
    pub fn read(text: &str) -> Option<(Self, &str)> {
        let first = text.lines().next()?.trim_end();
        let scope = if first == WHOLE_APP {
            Self::App
        } else {
            let rest = first.strip_prefix("[Editing view")?.strip_suffix(']')?;
            let (ids, _) = rest.strip_prefix('s').unwrap_or(rest).split_once(':')?;
            Self::Views(ids.split(',').map(|id| id.trim().to_owned()).collect())
        };
        Some((scope, text.split_once("\n\n").map_or("", |(_, typed)| typed)))
    }

    /// Returns the names of the views, falling back to an id the plan no longer has.
    fn titles<'a>(&'a self, plan: &'a AppPlan) -> Vec<&'a str> {
        match self {
            Self::App => plan.views.iter().map(|v| v.title.as_str()).collect(),
            Self::Views(ids) => ids
                .iter()
                .map(|id| plan.view(id).map_or(id.as_str(), |v| v.title.as_str()))
                .collect(),
        }
    }

    /// Returns "Rehearse", "Setlist and Parts" or "Whole app".
    pub fn label(&self, plan: Option<&AppPlan>) -> String {
        match (self, plan) {
            (Self::App, _) => "Whole app".to_owned(),
            (Self::Views(_), Some(plan)) => and_list(&self.titles(plan)),
            (Self::Views(ids), None) => ids.join(", "),
        }
    }

    /// Returns what the composer promises about the rest of the app.
    pub fn reach(&self, plan: &AppPlan) -> String {
        let others: Vec<&str> = plan
            .views
            .iter()
            .filter(|v| !self.covers(&v.id))
            .map(|v| v.title.as_str())
            .collect();
        match (self, plan.views.len()) {
            (_, 1) => "This app has one view.".to_owned(),
            (Self::App, 2) => "Changes can reach both views.".to_owned(),
            (Self::App, n) => format!("Changes can reach all {} views.", count_word(n)),
            (Self::Views(_), _) if others.is_empty() => "Every view can change.".to_owned(),
            (Self::Views(_), _) => format!("{} won’t change.", and_list(&others)),
        }
    }
}

/// Returns the views that `text` names by title or id. A longer name wins over a shorter one
/// inside it, so "Song setup" does not also name a view called "Song".
pub(super) fn named_views(text: &str, plan: &AppPlan) -> Vec<String> {
    let mut text = text.to_lowercase();
    let mut names: Vec<(String, &str)> = plan
        .views
        .iter()
        .flat_map(|v| [(v.title.to_lowercase(), v.id.as_str()), (v.id.clone(), v.id.as_str())])
        .filter(|(name, _)| !name.is_empty())
        .collect();
    names.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
    let mut found = Vec::new();
    for (name, id) in names {
        let mut from = 0;
        while let Some(at) = text[from..].find(&name).map(|i| i + from) {
            let end = at + name.len();
            let inside = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
            if inside(text[..at].chars().next_back()) || inside(text[end..].chars().next()) {
                from = end;
                continue;
            }
            text.replace_range(at..end, &" ".repeat(name.len()));
            found.push(id);
            from = end;
        }
    }
    let named = plan.views.iter().filter(|v| found.contains(&v.id.as_str()));
    named.map(|v| v.id.clone()).collect()
}

/// Joins names the way a sentence does: "A", "A and B", "A, B and C".
pub(super) fn and_list(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

pub(super) fn count_word(n: usize) -> String {
    const WORDS: [&str; 10] = [
        "no", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine",
    ];
    WORDS.get(n).map_or_else(|| n.to_string(), |w| (*w).to_owned())
}

/// One way to go on that an agent offered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Choice {
    pub label: String,
    /// The views that would change, by id.
    pub views: Vec<String>,
    /// What happens to the others.
    pub detail: String,
}

/// Splits the `Option: label | view, view | detail` lines off the end of an agent's reply.
/// Anything but two or more of them at the very end is ordinary text.
pub(super) fn read_choices(text: &str) -> Option<(&str, Vec<Choice>)> {
    let mut choices = Vec::new();
    let mut start = text.len();
    for line in text.trim_end().lines().rev() {
        let at = line.as_ptr() as usize - text.as_ptr() as usize;
        let trimmed = line.trim().trim_start_matches(['-', '*']).trim();
        // Agents sometimes copy the code fence around the example.
        if trimmed.is_empty() || trimmed.starts_with("```") {
            start = at;
            continue;
        }
        let Some(rest) = trimmed.strip_prefix("Option:") else {
            break;
        };
        let mut parts = rest.splitn(3, '|').map(str::trim);
        let label = parts.next().unwrap_or_default().to_owned();
        if label.is_empty() {
            break;
        }
        let views = parts
            .next()
            .unwrap_or_default()
            .split(',')
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty())
            .collect();
        choices.push(Choice {
            label,
            views,
            detail: parts.next().unwrap_or_default().to_owned(),
        });
        start = at;
    }
    if choices.len() < 2 {
        return None;
    }
    choices.reverse();
    Some((text[..start].trim_end(), choices))
}

/// Returns where each view sits on its canvas, with the ones that may change lit, from its canvas
/// position. Frames whose tops are less than half a frame apart share a row, so a nudged frame
/// does not start one of its own.
pub(super) fn mini_map(views: &[((f32, f32), bool)]) -> MapCells {
    let rank = |axis: fn(&(f32, f32)) -> f32, slack: f32| {
        let mut stops: Vec<f32> = views.iter().map(|(at, _)| axis(at)).collect();
        stops.sort_by(f32::total_cmp);
        stops.dedup_by(|b, a| *b - *a < slack);
        move |v: f32| stops.iter().rposition(|s| *s <= v).unwrap_or(0)
    };
    let (col, row) = (rank(|p| p.0, 400.), rank(|p| p.1, 300.));
    views
        .iter()
        .map(|((x, y), lit)| (col(*x), row(*y), *lit))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::project::ViewSpec;
    use std::path::PathBuf;

    fn plan(ids: &[(&str, &str)]) -> AppPlan {
        AppPlan {
            package: "rehearsal".into(),
            manifest: PathBuf::from("/ws/rehearsal/Cargo.toml"),
            title: "Rehearsal player".into(),
            views: ids
                .iter()
                .map(|(id, title)| ViewSpec {
                    id: (*id).into(),
                    title: (*title).into(),
                    ..Default::default()
                })
                .collect(),
        }
    }

    #[test]
    fn an_answer_names_views_by_title_or_id_but_not_by_part_of_a_name() {
        let view = |id: &str, title: &str| crate::workbench::project::ViewSpec {
            id: id.into(),
            title: title.into(),
            ..Default::default()
        };
        let plan = AppPlan {
            package: "rehearsal".into(),
            manifest: "/ws/rehearsal/Cargo.toml".into(),
            title: "Rehearsal player".into(),
            views: vec![view("song", "Song"), view("song-setup", "Song setup"), view("parts", "Parts")],
        };
        assert_eq!(named_views("Song setup and Parts", &plan), ["song-setup", "parts"]);
        assert_eq!(named_views("Only SONG", &plan), ["song"]);
        assert_eq!(named_views("song-setup", &plan), ["song-setup"]);
        assert!(named_views("Counterparts, songs", &plan).is_empty());
    }

    #[test]
    fn a_scope_survives_the_trip_through_a_message() {
        let plan = plan(&[("setlist", "Setlist: tonight"), ("song-setup", "Song setup")]);
        for scope in [
            Scope::App,
            Scope::view("song-setup"),
            Scope::Views(vec!["setlist".into(), "song-setup".into()]),
        ] {
            let sent = format!("{}\n\nMake it green\n\nand bigger", scope.preamble(&plan));
            assert_eq!(
                Scope::read(&sent),
                Some((scope, "Make it green\n\nand bigger"))
            );
        }
        assert_eq!(Scope::read("Build a chord explorer"), None);
        assert_eq!(Scope::read("[Editing viewpoints]\n\nhello"), None);
    }

    #[test]
    fn the_composer_says_what_a_change_can_reach() {
        let four = plan(&[
            ("setlist", "Setlist"),
            ("rehearse", "Rehearse"),
            ("song-setup", "Song setup"),
            ("parts", "Parts"),
        ]);
        assert_eq!(Scope::App.reach(&four), "Changes can reach all four views.");
        assert_eq!(
            Scope::view("rehearse").reach(&four),
            "Setlist, Song setup and Parts won’t change."
        );
        assert_eq!(
            Scope::App.reach(&plan(&[("echo", "Echo")])),
            "This app has one view."
        );
        assert_eq!(Scope::view("rehearse").label(Some(&four)), "Rehearse");
    }

    #[test]
    fn options_are_read_only_from_the_end_of_a_reply() {
        let reply = "Rehearse shows these too.\n\n```text\nOption: Both | song-setup, rehearse | They match.\n- Option: Only Song setup | song-setup\n```\n";
        let (before, choices) = read_choices(reply).expect("options");
        assert_eq!(before, "Rehearse shows these too.");
        assert_eq!(choices.len(), 2);
        assert_eq!(choices[0].views, ["song-setup", "rehearse"]);
        assert_eq!(choices[0].detail, "They match.");
        assert_eq!(choices[1].label, "Only Song setup");
        assert_eq!(choices[1].detail, "");

        assert!(read_choices("Option: A | a | x\nOption: B | b | y\nDone.").is_none());
        assert!(read_choices("Option: only one | a | x").is_none());
        assert!(read_choices("").is_none());
    }

    #[test]
    fn the_mini_map_keeps_nudged_frames_in_their_row() {
        let map = mini_map(&[
            ((48., 48.), false),
            ((1024., 56.), true),
            ((48., 804.), false),
            ((1032., 796.), false),
        ]);
        assert_eq!(
            map,
            [(0, 0, false), (1, 0, true), (0, 1, false), (1, 1, false)]
        );
    }
}
