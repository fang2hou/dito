use serde::Deserialize;
use serde_json::{Value, json};

use super::history::{Search, shortened};
use super::{Found, moment, unreadable};
use crate::store::Store;
use crate::transcription::{BLOCK_GAP, MeetingContext, SpeakerNames, TranscriptionStatus};

/// Claude Code cuts an answer at 25,000 tokens, and a Japanese character can take more than one.
const PAGE_CHARS: usize = 12_000;

const NAMES: SpeakerNames<'static> = SpeakerNames { me: "User", others: "Others" };

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Meeting {
    meeting: Value,
    #[serde(default)]
    notes_only: bool,
    page: Option<usize>,
}

pub(super) fn list(store: &Store, status: &TranscriptionStatus, wanted: &Search) -> Found {
    let offset = store.utc_offset_secs();
    let live = status.state.transcript_id();
    let meetings: Vec<_> = store
        .find_transcripts(wanted.text.as_deref(), wanted.since_ts(offset)?, wanted.limit())
        .map_err(unreadable)?
        .iter()
        .map(|(meeting, has_notes)| {
            json!({
                "id": meeting.id,
                "started_at": moment::local(meeting.started_ts, offset),
                "length_minutes": meeting.length_ms.map(minutes),
                "live": live == Some(meeting.id),
                "has_notes": has_notes,
                "content": { "title": meeting.title.trim(), "beginning": shortened(meeting.preview.trim()).0 }
            })
        })
        .collect();
    let count = meetings.len();
    Ok((json!({ "meetings": meetings }), count))
}

/// The notes come with the first page only.
pub(super) fn read(store: &Store, status: &TranscriptionStatus, wanted: &Meeting) -> Found {
    let id = wanted.id(status)?;
    let Some(meeting) = MeetingContext::read(store, status, id).map_err(unreadable)? else {
        return Err(format!("There is no meeting with the id {id}."));
    };
    let offset = store.utc_offset_secs();
    let page = wanted.page.unwrap_or(1);
    let mut content = json!({ "title": meeting.title });
    if page == 1 || wanted.notes_only {
        // The transcript is still worth reading without them.
        let notes = store.load_meeting_notes(id).map_err(unreadable).ok().flatten();
        content["notes"] = json!(notes.map(|notes| notes.memo));
    }
    let mut read = json!({
        "id": id,
        "started_at": moment::local(meeting.started_ts, offset),
        "length_minutes": meeting.duration_ms.map(minutes),
        "live": meeting.live
    });
    if !wanted.notes_only {
        let mut pages = pages(meeting.blocks(NAMES, true, offset));
        let count = pages.len();
        if !(1..=count).contains(&page) {
            return Err(format!("This meeting has pages 1 to {count}."));
        }
        content["transcript"] = pages.swap_remove(page - 1).into();
        read["page"] = page.into();
        read["pages"] = count.into();
        if meeting.live && page == count {
            read["read_on"] = format!(
                "The meeting is still being recorded, so this page can grow. To read on later, start with page {page} \
                 again."
            )
            .into();
        }
    }
    read["content"] = content;
    Ok((read, 1))
}

impl Meeting {
    fn id(&self, status: &TranscriptionStatus) -> Result<i64, String> {
        if self.meeting == "current" {
            return status.state.transcript_id().ok_or_else(|| "No meeting is being recorded now.".to_owned());
        }
        self.meeting
            .as_i64()
            .or_else(|| self.meeting.as_str()?.parse().ok())
            .ok_or_else(|| "A meeting is its id from the list of meetings, or \"current\".".to_owned())
    }
}

fn minutes(ms: u64) -> u64 {
    ms.div_ceil(60_000)
}

/// At least one page, and at least one utterance on each when there are any.
fn pages(blocks: impl Iterator<Item = String>) -> Vec<String> {
    let mut pages = vec![String::new()];
    let mut chars = 0;
    for block in blocks {
        let more = block.chars().count();
        if chars > 0 && chars + BLOCK_GAP.len() + more > PAGE_CHARS {
            pages.push(String::new());
            chars = 0;
        }
        let page = pages.last_mut().expect("there is a page");
        if chars > 0 {
            page.push_str(BLOCK_GAP);
            chars += BLOCK_GAP.len();
        }
        page.push_str(&block);
        chars += more;
    }
    pages
}
