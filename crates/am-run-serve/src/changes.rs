//! What changed in a run since it was last looked at, as the items of its feed.

use am_run_api::{Item, RunFollowItem, RunParts, View};

/// The items that turn `last` into `now`. A change they have no words for (another run, a step gone or put between two
/// others, other units) is told as a new snapshot.
pub(crate) fn changes<P: RunParts>(last: Option<&View<P>>, now: Option<&View<P>>) -> Vec<Item<P>> {
    let (last, now) = match (last, now) {
        (None, None) => return Vec::new(),
        (Some(last), Some(now)) if follows::<P>(last, now) => (last, now),
        (_, now) => return vec![RunFollowItem::Snapshot { run: now.cloned().map(Box::new) }],
    };
    let mut out = Vec::new();
    for (at, step) in now.steps.iter().enumerate() {
        if last.steps.get(at) != Some(step) {
            out.push(RunFollowItem::Step { step: step.clone() });
        }
    }
    for (was, unit) in last.units.iter().zip(&now.units) {
        if was != unit {
            out.push(RunFollowItem::Unit { unit: unit.clone() });
        }
    }
    if last.limits != now.limits {
        out.push(RunFollowItem::Limits { limits: now.limits.clone() });
    }
    if last.ways != now.ways {
        out.push(RunFollowItem::Ways { ways: now.ways.clone() });
    }
    if last.own != now.own {
        out.push(RunFollowItem::Own { own: now.own.clone() });
    }
    // the head comes last: a client that reads an end has everything before it
    if last.entry.head != now.entry.head {
        out.push(RunFollowItem::Head { head: now.entry.head.clone() });
    }
    out
}

/// Whether `now` is the same run with the same units, and steps only changed or added at the end.
fn follows<P: RunParts>(last: &View<P>, now: &View<P>) -> bool {
    let same = last.entry.workspace == now.entry.workspace
        && last.entry.head.id == now.entry.head.id
        && last.entry.own == now.entry.own;
    let units = last.units.iter().map(|unit| &unit.id).eq(now.units.iter().map(|unit| &unit.id));
    let steps = last.steps.len() <= now.steps.len()
        && last.steps.iter().zip(&now.steps).all(|(was, step)| was.step.id == step.step.id);
    same && units && steps
}
