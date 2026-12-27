//! `search`: the words of this project's conversations, from the transcripts in the project. Claude does not
//! start, so agents that do not run and archived ones count too.

use crate::{disk, items, known, request, transcript::Store};
use anyhow::{Context, Result, bail};
use std::{
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use sw8_contract::search::{Found, Hit, Problem, Search, Session, matched};
use uuid::Uuid;

/// sw8shop gives 10 s. A conversation that is not begun by then is named as a problem.
const TIME: Duration = Duration::from_secs(8);

pub fn run() -> Result<()> {
    let ask: Search = request()?;
    known(ask.contract, 1)?;
    crate::print(&search(&ask))
}

fn search(ask: &Search) -> Found {
    let end = Instant::now() + TIME;
    let store = Store(ask.data.clone());
    // The newest first, so that the oldest ones are left out if the time ends.
    let mut sessions: Vec<_> = ask.sessions.iter().collect();
    sessions.sort_by_cached_key(|one| {
        let file = one.session.parse().ok().map(|id| store.file(id));
        std::cmp::Reverse(file.and_then(|file| file.metadata().and_then(|file| file.modified()).ok()))
    });
    let (next, found) = (AtomicUsize::new(0), Mutex::new(Found::default()));
    // Parsing is the slow part. Each thread holds one conversation in memory, so only two run.
    let threads = thread::available_parallelism().map_or(1, |count| count.get()).min(2);
    thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while let Some(&session) = sessions.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let hits = match Instant::now() < end {
                        true => hits(ask, &store, session),
                        false => Err(anyhow::anyhow!("the time ran out before this conversation")),
                    };
                    let mut found = found.lock().unwrap();
                    match hits {
                        Ok(hits) => found.hits.extend(hits),
                        Err(error) => found
                            .problems
                            .push(Problem { session: session.session.clone(), text: format!("{error:#}") }),
                    }
                }
            });
        }
    });
    let mut found = found.into_inner().unwrap();
    found.hits.sort_by_key(|hit| std::cmp::Reverse(hit.at));
    found.more = found.hits.len().saturating_sub(ask.count as usize) as u32;
    found.hits.truncate(ask.count as usize);
    found
}

fn hits(ask: &Search, store: &Store, session: &Session) -> Result<Vec<Hit>> {
    let id: Uuid = session.session.parse().context("the id of the conversation")?;
    let Some(source) = store.source(id)? else {
        if store.is_empty(id) {
            return Ok(vec![]);
        }
        bail!("the conversation is missing");
    };
    let text = disk::text(&store.file(source))?.context("the conversation is gone")?;
    let items = items::all(&text, &session.folder).into_iter();
    Ok(items
        .filter_map(|item| {
            let text = matched(&item, &ask.text, ask.tools)?;
            let session = session.session.clone();
            Some(Hit { session, item: item.id, kind: item.kind, at: item.at, text })
        })
        .collect())
}
