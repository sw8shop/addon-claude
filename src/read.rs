//! `read`: the chat of an agent that does not run, from its transcript in the project. Claude does not start,
//! so this works without a login and when a limit is used up.

use crate::{disk, items, known, request, times, transcript::Store};
use anyhow::{Context, Result, bail};
use sw8_contract::agent::{Items, Read};
use uuid::Uuid;

/// sw8shop takes 1 MiB, also with what stands around the items.
const MOST: usize = 1_000_000;

pub fn run() -> Result<()> {
    let ask: Read = request()?;
    known(ask.contract, 1)?;
    crate::print(&read(&ask)?)
}

fn read(ask: &Read) -> Result<Items> {
    let id: Uuid = ask.session.parse().context("the id of the conversation")?;
    let store = Store(ask.data.clone());
    let Some(source) = store.source(id)? else {
        if store.is_empty(id) && ask.before.is_none() && ask.around.is_none() && ask.after.is_none() {
            return Ok(Items { items: vec![], more: false, later: false });
        }
        bail!("the conversation of this agent is missing: {}", store.file(id).display());
    };
    let file = store.file(source);
    let text = disk::text(&file)?.with_context(|| format!("{} is gone", file.display()))?;
    let mut items = times::add(items::all(&text, &ask.folder), &store.times(id));
    let (before, around, after) = (ask.before.as_deref(), ask.around.as_deref(), ask.after.as_deref());
    let Some((mut range, anchor)) = items::page(&items, before, around, after, ask.count as usize) else {
        bail!("the conversation has no item {}", before.or(around).or(after).unwrap_or_default());
    };
    let mut anchor = range.start + anchor;
    let mut sizes = vec![0; items.len()];
    for at in range.clone() {
        sizes[at] = serde_json::to_vec(&items[at])?.len() + 1;
        if sizes[at] > MOST {
            items[at].text = items::cut(std::mem::take(&mut items[at].text));
            sizes[at] = serde_json::to_vec(&items[at])?.len() + 1;
        }
    }
    // Too much for one answer: the side that is farther from the item of the request gives way.
    anchor = anchor.min(range.end.saturating_sub(1));
    while range.len() > 1 && sizes[range.clone()].iter().sum::<usize>() > MOST {
        if anchor - range.start >= range.end - 1 - anchor {
            range.start += 1;
        } else {
            range.end -= 1;
        }
    }
    let (more, later) = (range.start > 0, (around.is_some() || after.is_some()) && range.end < items.len());
    Ok(Items { items: items.drain(range).collect(), more, later })
}
