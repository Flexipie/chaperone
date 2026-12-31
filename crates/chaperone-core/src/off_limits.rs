//! A finding that only says a line is out of date, in a file the base branch's `REVIEW.md` names
//! as `no_edit`: the lane may not fix it, so it goes in the PR text and does not block. A session
//! says that this is all a finding says; which files those are is never its word nor the lane's.

use serde_json::{Value, json};

use crate::checks::NOTE_CHARS;
use crate::glob::glob;
use crate::ledger::Finding;
use crate::review::{Facts, Ruling, cut};

/// The answer's field, and the stored finding's: what the code does now.
pub const FIELD: &str = "out_of_date";

/// Whether `path` is such a file, and the change leaves it alone.
pub(crate) fn names(facts: &Facts, path: &str) -> bool {
    facts.no_edit.iter().any(|g| glob(g, path)) && facts.files.iter().all(|f| f.path != path)
}

/// Empty where the repo names no such file, as [`asked`] then leaves the schema.
pub(crate) fn section(facts: &Facts) -> String {
    if facts.no_edit.is_empty() {
        return String::new();
    }
    format!(
        "\n## Files agents may not edit\n\nThe base branch's `REVIEW.md` names these in `no_edit`, so \
         the author of this change cannot correct a line in them:\n\n{}\nIn your answer, \
         `{FIELD}` is null, but for a finding that says nothing more than that a line in such a \
         file no longer matches the code: there it is one or two sentences on what the code does \
         now, `path` and `line` are that line's, and the severity is no `blocker`. The harness puts \
         it in the pull request's text, and it is never the reason for a `no`. When the code is \
         wrong too, or you are not sure that it is right, leave it null.\n",
        crate::review::fenced("", &facts.no_edit.join("\n"))
    )
}

/// `schema` with [`FIELD`] on each item of its list `items`, and on a ruling where that line is.
pub(crate) fn asked(mut schema: Value, items: &str, facts: &Facts) -> Value {
    let item = &mut schema["properties"][items]["items"];
    if !facts.no_edit.is_empty()
        && let Some(required) = item["required"].as_array_mut()
    {
        required.push(json!(FIELD));
        if items == "rulings" {
            required.extend([json!("path"), json!("line")]);
            item["properties"]["path"] = json!({"type": ["string", "null"]});
            item["properties"]["line"] = json!({"type": ["integer", "null"]});
        }
        item["properties"][FIELD] = json!({"type": ["string", "null"]});
    }
    schema
}

/// Makes each such finding an `improvement`. Any other loses the field and blocks as its severity
/// says: one in a file the change edits, one with no line, a `blocker`, an `owner:` one.
pub(crate) fn settle<'a>(found: impl IntoIterator<Item = &'a mut Finding>, facts: &Facts) {
    for f in found {
        let now = f.rest.remove(FIELD).unwrap_or_default();
        let words = now.as_str().unwrap_or_default().split_whitespace();
        let now = words.collect::<Vec<_>>().join(" ");
        let path = f.path.as_deref().unwrap_or_default();
        let off_limits = names(facts, path);
        let line = f.rest.get("line").is_some_and(Value::is_u64);
        if now.is_empty() || !off_limits || !line || owners(f) || f.severity == "blocker" {
            continue;
        }
        let own = std::mem::replace(&mut f.severity, "improvement".into());
        if own != f.severity {
            f.rest.entry("raised_as").or_insert(json!(own));
        }
        f.rest.insert(FIELD.into(), json!(cut(&now, NOTE_CHARS)));
    }
}

/// What the check of the extra reviewers' findings is told on top of [`section`].
pub(crate) fn rulings(facts: &Facts) -> String {
    match facts.no_edit.is_empty() {
        true => String::new(),
        false => {
            section(facts)
                + "\nThe reviewers were not told of these files. So give the three on your ruling, `path` and \
               `line` as the stale line's own, whatever path, line or severity the finding has; all \
               three are null on any other.\n"
        }
    }
}

/// [`settle`] on the word of the check of an extra reviewer's finding `f`: the reviewer was not
/// told of these files, so its own severity, place and [`FIELD`] do not decide.
pub(crate) fn settle_ruled(f: &mut Finding, ruling: &Ruling, facts: &Facts) {
    f.rest.remove(FIELD);
    let mut told = f.clone();
    if told.severity == "blocker" {
        told.severity = "risk".into();
        told.rest.insert("raised_as".into(), json!("blocker"));
    }
    told.path = ruling.path.clone();
    told.rest.insert("line".into(), json!(ruling.line));
    told.rest.insert(FIELD.into(), json!(ruling.out_of_date));
    settle([&mut told], facts);
    if told.rest.contains_key(FIELD) {
        *f = told;
    }
}

/// Whether [`settle_ruled`] left `f` blocking only for want of a line, which `first`, settled in
/// the same file, has.
pub(crate) fn repeats(f: &Finding, ruling: &Ruling, first: &Finding) -> bool {
    let now = ruling.out_of_date.as_deref().unwrap_or_default();
    first.rest.contains_key(FIELD)
        && !now.trim().is_empty()
        && ruling.line.is_none()
        && ruling.path == first.path
        && !owners(f)
}

fn owners(f: &Finding) -> bool {
    f.title.to_lowercase().starts_with("owner:")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::ChangedFile;
    use crate::review::{findings, schema};

    fn facts(no_edit: &[&str]) -> Facts {
        let changed = |path: &str| ChangedFile {
            path: path.into(),
            added: Some(1),
            removed: Some(0),
            untracked: false,
        };
        Facts {
            files: vec![changed("docs/mine.md")],
            no_edit: no_edit.iter().map(|g| (*g).to_string()).collect(),
            ..crate::review::tests::facts(String::new())
        }
    }

    #[test]
    fn only_a_named_line_of_an_unchanged_off_limits_file_stops_blocking() {
        for (change, to) in [
            (json!({}), "improvement"),
            (json!({"severity": "convention"}), "improvement"),
            (json!({"out_of_date": null}), "risk"),
            (json!({"out_of_date": " "}), "risk"),
            (json!({"line": null}), "risk"),
            (json!({"path": "src/a.rs"}), "risk"),
            (json!({"path": "docs/mine.md"}), "risk"),
            (json!({"severity": "blocker"}), "blocker"),
            (json!({"title": "Owner: a gate fails open"}), "risk"),
        ] {
            let mut item = json!({"severity": "risk", "title": "t", "body": "b",
                "path": "docs/a.md", "line": 3, "out_of_date": "it\n is now"});
            let fields = change.as_object().unwrap().clone();
            item.as_object_mut().unwrap().extend(fields);
            let mut found = findings("lean", json!({"findings": [item]})).unwrap();
            settle(&mut found, &facts(&["docs/**"]));
            assert_eq!(found[0].severity, to, "{change}");
            let kept = found[0].rest.get(FIELD);
            let now = json!("it is now");
            assert_eq!(kept, (to == "improvement").then_some(&now), "{change}");
        }
    }

    #[test]
    fn a_repo_that_names_no_file_is_asked_nothing_more() {
        let none = facts(&[]);
        assert_eq!(section(&none), "");
        assert_eq!(asked(schema(), "findings", &none), schema());
        let some = asked(schema(), "findings", &facts(&["a"]));
        let item = &some["properties"]["findings"]["items"];
        assert!(item["required"].as_array().unwrap().contains(&json!(FIELD)));
    }

    #[test]
    fn the_check_of_an_extra_finding_decides_not_the_reviewer_that_raised_it() {
        for (said, line, to) in [
            (Some("it is now"), Some(3), "improvement"),
            (Some("it is now"), None, "blocker"),
            (None, Some(3), "blocker"),
        ] {
            let item = json!({"severity": "blocker", "title": "t", "body": "b",
                "path": "src/a.rs", "line": 42, "out_of_date": "the reviewer's own word"});
            let mut found = findings("agy", json!({"findings": [item]})).unwrap();
            let ruling = Ruling {
                key: "k".into(),
                verdict: "verified".into(),
                why: "w".into(),
                same_as: None,
                out_of_date: said.map(String::from),
                path: Some("docs/a.md".into()),
                line,
            };
            settle_ruled(&mut found[0], &ruling, &facts(&["docs/**"]));
            assert_eq!(found[0].severity, to, "{said:?} {line:?}");
            let now = (to == "improvement").then(|| json!("it is now"));
            assert_eq!(found[0].rest.get(FIELD), now.as_ref(), "{said:?} {line:?}");
        }
    }
}
