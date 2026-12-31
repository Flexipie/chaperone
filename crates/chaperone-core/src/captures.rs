//! What a lane's UI change looks like (#897), kept on its `lane.updated` events. The files are in
//! a commit on a branch of their own, so a link goes by that commit.

use serde::{Deserialize, Serialize};

use crate::ledger::{Ledger, LedgerError, Payload};
use crate::merge::short;
use crate::pipeline::sha_prefix_eq;
use crate::verdict;
use crate::work::{Mark, Point};

/// In the harness's `diff`: how many UI files the lane changes, and the commit whose captures
/// still show them.
pub const UI_FILES: &str = "ui_files";
pub const CARRIED_FROM: &str = "captures_carried_from";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Captures {
    /// The lane's commit they are of.
    pub shows: String,
    /// The commit that holds the files, and the branch it was pushed to. None with a `reason`.
    pub commit: Option<String>,
    pub branch: Option<String>,
    pub files: Vec<File>,
    /// Why there are none.
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct File {
    pub path: String,
    pub url: String,
    pub kind: Kind,
    pub side: Side,
    pub label: String,
    /// What moves, which a picture cannot show.
    pub moves: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Picture,
    Video,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Before,
    After,
}

/// The captures as the card has them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Shown {
    #[serde(flatten)]
    pub captures: Captures,
    /// The lane's UI files are not the same in the commit they show and the card's.
    pub out_of_date: bool,
    /// Whether their branch no longer has their commit. None until GitHub is asked.
    pub gone: Option<bool>,
}

/// Whether captures of `shows` show the UI of `head`, whose harness diff is `diff`.
pub(crate) fn current(shows: &str, head: &str, diff: Option<&Payload>) -> bool {
    let carried = diff.and_then(|d| d.rest.get(CARRIED_FROM));
    sha_prefix_eq(head, shows, 7..=64, true) || carried.is_some_and(|from| *from == *shows)
}

impl Shown {
    pub(crate) fn on(ledger: &Ledger, work: i64, head: &str) -> Result<Option<Shown>, LedgerError> {
        let Some(captures) = ledger.lane_captures(work)? else {
            return Ok(None);
        };
        let diff = verdict::newest(ledger, work, "diff", head)?;
        let diff = diff.as_ref().map(|(_, diff)| diff);
        Ok(Some(Shown {
            out_of_date: !current(&captures.shows, head, diff),
            gone: None,
            captures,
        }))
    }

    /// What they are, and what is wrong with them. No file is named once they are gone.
    pub fn title(&self) -> String {
        let of = &self.captures;
        let at = short(&of.shows);
        let mut title = match &of.reason {
            Some(why) => format!("none for {at}: {why}"),
            None if self.gone == Some(true) => {
                format!("of {at} are gone: their branch no longer has them")
            }
            None => format!("of {at}"),
        };
        if self.out_of_date {
            title += " (out of date: this commit has another UI)";
        }
        title
    }

    pub(crate) fn rows(&self) -> Vec<Point> {
        let mut title = format!("captures: {}", self.title());
        let mark = match self.gone {
            gone if self.out_of_date || gone == Some(true) => Mark::Bad,
            None if self.captures.commit.is_some() => {
                title += " (not checked that their branch still has them)";
                Mark::Unchecked
            }
            _ => Mark::Note,
        };
        let files = self.files().iter();
        let files = files.map(|f| format!("capture: {}: {}", f.said(), f.url));
        let files = files.map(|text| Point::new(Mark::Note, text));
        std::iter::once(Point::new(mark, title))
            .chain(files)
            .collect()
    }

    pub fn files(&self) -> &[File] {
        match self.gone {
            Some(true) => &[],
            _ => &self.captures.files,
        }
    }
}

impl File {
    pub fn said(&self) -> String {
        let side = match self.side {
            Side::Before => "before",
            Side::After => "after",
        };
        let moves = self.moves.as_ref();
        let moves = moves.map_or_else(String::new, |what| format!(" ({what})"));
        format!("{}, {side}{moves}", self.label)
    }
}
