//! What a change does to a prompt, line by line, as the card shows it (`design:hud/agent-confirm`).

use super::access::{PromptName, readable};
use crate::prompts::AppRules;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptChange {
    pub prompt: PromptName,
    /// Brings the user's own text back.
    pub undo: bool,
    pub old: AppRules,
    pub new: AppRules,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    Removed(String),
    Added(String),
    Unchanged(String),
    /// This many unchanged lines.
    Folded(usize),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Difference {
    pub added: usize,
    pub removed: usize,
    pub instruction: Vec<Line>,
    pub examples: Vec<Line>,
}

impl PromptChange {
    pub fn difference(&self) -> Difference {
        let instruction = compare(&lines(&self.old.instruction), &lines(&self.new.instruction));
        // Each as a whole, so that moving the border between two examples is a change as well.
        let examples = compare(&self.old.samples, &self.new.samples);
        let count = |wanted: fn(&Line) -> bool| instruction.iter().chain(&examples).filter(|line| wanted(line)).count();
        Difference {
            added: count(|line| matches!(line, Line::Added(_))),
            removed: count(|line| matches!(line, Line::Removed(_))),
            instruction: fold(instruction),
            examples: fold(examples),
        }
    }
}

pub(super) fn lines(text: &str) -> Vec<String> {
    if text.is_empty() { Vec::new() } else { text.split('\n').map(str::to_owned).collect() }
}

pub(super) enum Step<'a> {
    Removed(&'a [String]),
    Added(&'a [String]),
    Unchanged(&'a [String]),
}

fn compare(old: &[String], new: &[String]) -> Vec<Line> {
    let steps = steps(old, new);
    let shown = steps.into_iter().flat_map(|step| {
        let (kind, texts): (fn(String) -> Line, _) = match step {
            Step::Removed(texts) => (Line::Removed, texts),
            Step::Added(texts) => (Line::Added, texts),
            Step::Unchanged(texts) => (Line::Unchanged, texts),
        };
        texts.iter().flat_map(|text| text.split('\n')).map(move |line| kind(readable(line)))
    });
    shown.collect()
}

/// The longest common subsequence stays, and in every gap the removed texts come before the added ones.
pub(super) fn steps<'a>(old: &'a [String], new: &'a [String]) -> Vec<Step<'a>> {
    let start = old.iter().zip(new).take_while(|(old, new)| old == new).count();
    let end = old[start..].iter().rev().zip(new[start..].iter().rev()).take_while(|(old, new)| old == new).count();
    let (before, after) = (&old[start..old.len() - end], &new[start..new.len() - end]);

    let width = after.len() + 1;
    let mut common = vec![0u32; (before.len() + 1) * width];
    for i in (0..before.len()).rev() {
        for j in (0..after.len()).rev() {
            common[i * width + j] = if before[i] == after[j] {
                common[(i + 1) * width + j + 1] + 1
            } else {
                common[(i + 1) * width + j].max(common[i * width + j + 1])
            };
        }
    }

    let mut result = vec![Step::Unchanged(&old[..start])];
    let (mut i, mut j) = (0, 0);
    let mut gap = (0, 0);
    while i < before.len() && j < after.len() {
        if before[i] == after[j] {
            result.push(Step::Removed(&before[gap.0..i]));
            result.push(Step::Added(&after[gap.1..j]));
            result.push(Step::Unchanged(&before[i..=i]));
            (i, j) = (i + 1, j + 1);
            gap = (i, j);
        } else if common[(i + 1) * width + j] >= common[i * width + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    result.push(Step::Removed(&before[gap.0..]));
    result.push(Step::Added(&after[gap.1..]));
    result.push(Step::Unchanged(&old[old.len() - end..]));
    result
}

/// One unchanged line stays on each side of a change. A longer stretch becomes one line with its count.
fn fold(lines: Vec<Line>) -> Vec<Line> {
    let unchanged = |line: &Line| matches!(line, Line::Unchanged(_));
    let total = lines.len();
    let mut result = Vec::new();
    let mut at = 0;
    for stretch in lines.chunk_by(|a, b| unchanged(a) == unchanged(b)) {
        let before = usize::from(at > 0);
        at += stretch.len();
        let after = usize::from(at < total);
        if unchanged(&stretch[0]) && stretch.len() > before + after + 1 {
            result.extend_from_slice(&stretch[..before]);
            result.push(Line::Folded(stretch.len() - before - after));
            result.extend_from_slice(&stretch[stretch.len() - after..]);
        } else {
            result.extend_from_slice(stretch);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::Line::{Added, Folded, Removed, Unchanged};
    use super::*;
    use crate::i18n::Lang;
    use crate::prompts::PromptId;

    fn rules(instruction: &str, samples: &[&str]) -> AppRules {
        AppRules { instruction: instruction.into(), samples: samples.iter().map(|&sample| sample.into()).collect() }
    }

    fn difference(old: AppRules, new: AppRules) -> Difference {
        let id = PromptId { language: Lang::Ja, target: None };
        PromptChange { prompt: PromptName { id, app: None }, undo: false, old, new }.difference()
    }

    fn removed(line: &str) -> Line {
        Removed(line.into())
    }

    fn added(line: &str) -> Line {
        Added(line.into())
    }

    fn unchanged(line: &str) -> Line {
        Unchanged(line.into())
    }

    #[test]
    fn a_small_change_keeps_one_line_on_each_side_and_folds_the_rest() {
        let shown = difference(rules("1\n2\n3\n4\n5\n6\n7\n8\n9", &[]), rules("1\n2\n3\nx\ny\n5\n6\n7\nz\n9", &[]));
        assert_eq!(
            shown.instruction,
            [
                Folded(2),
                unchanged("3"),
                removed("4"),
                added("x"),
                added("y"),
                unchanged("5"),
                unchanged("6"),
                unchanged("7"),
                removed("8"),
                added("z"),
                unchanged("9"),
            ],
            "a stretch of one line is shown"
        );
        assert_eq!((shown.added, shown.removed), (3, 2));
        assert!(shown.examples.is_empty());
    }

    #[test]
    fn a_rewrite_shows_everything_it_removes_and_adds_with_the_removed_lines_first() {
        let shown = difference(rules("a\nb\nc", &[]), rules("d\nb2\ne\nf", &[]));
        assert_eq!(shown.instruction, [&["a", "b", "c"].map(removed)[..], &["d", "b2", "e", "f"].map(added)].concat());
        let first = difference(rules("", &[]), rules("a", &[]));
        assert_eq!((first.instruction, first.removed), (vec![added("a")], 0), "an empty prompt has no lines");
    }

    #[test]
    fn examples_are_a_part_of_their_own_and_compared_as_a_whole() {
        let old = rules("1\n2\n3", &["a\nb", "c"]);
        let shown = difference(old.clone(), rules("1\n2\n3", &["a", "b", "c", "d"]));
        assert_eq!(shown.instruction, [Folded(3)]);
        assert_eq!(
            shown.examples,
            [removed("a"), removed("b"), added("a"), added("b"), unchanged("c"), added("d")],
            "the border between two examples moved"
        );
        assert_eq!((shown.added, shown.removed), (3, 2));
    }

    #[test]
    fn a_change_of_the_indentation_alone_shows() {
        let shown = difference(rules("- a\n  - b\n\t- c", &[]), rules("- a\n    - b\n\t- c", &[]));
        assert_eq!(shown.instruction, [unchanged("- a"), removed("  - b"), added("    - b"), unchanged("    - c")]);
    }

    #[test]
    fn a_line_never_holds_what_hides_or_reorders_text() {
        let shown = difference(rules("a\u{202e}b", &[]), rules("a b", &["c\u{200b}d"]));
        assert_eq!(shown.instruction, [removed("a b"), added("a b")]);
        assert_eq!(shown.examples, [added("c d")]);
        let name = "\u{845b}\u{e0100}\u{57ce}";
        assert_eq!(
            difference(rules("", &[]), rules(name, &[])).instruction,
            [added(name)],
            "a form of a kanji is seen"
        );
    }
}
