//! Descriptor comparison is directional for specificity: a missing pointer in
//! a pattern covers a concrete value, but the concrete pattern cannot cover a wildcard.
use super::{compare_values, Clause, Tag};
use crate::{
    repository::Error,
    sandstorm_capnp::{
        grain_capnp::ui_view, powerbox_capnp::powerbox_descriptor::MatchQuality as Quality,
    },
};
use capnp::traits::HasTypeId;
use mongodb::bson::Bson;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Relation {
    Matches,
    Covers,
    Exact,
}

#[derive(Default)]
pub struct StopMatching(pub Arc<AtomicBool>);
impl Drop for StopMatching {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

pub struct MatchBudget {
    cancel: Arc<AtomicBool>,
}
impl Default for MatchBudget {
    fn default() -> Self {
        Self::new(Arc::default())
    }
}
impl MatchBudget {
    pub fn new(cancel: Arc<AtomicBool>) -> Self {
        Self { cancel }
    }
    pub(super) fn check(&self) -> capnp::Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(comparison_limit());
        }
        Ok(())
    }
}
fn comparison_limit() -> capnp::Error {
    capnp::Error::failed("Powerbox descriptor matching canceled".into())
}
const INVALID: Error = Error::Invalid("Invalid Powerbox descriptor.");

pub async fn parse_query(input: &[String]) -> Result<Vec<Clause>, Error> {
    struct Cancel(Arc<AtomicBool>);
    impl Drop for Cancel {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let guard = Cancel(Arc::default());
    let cancel = guard.0.clone();
    let input = input.to_vec();
    tokio::task::spawn_blocking(move || {
        let mut budget = MatchBudget::new(cancel);
        input
            .iter()
            .map(|s| super::read_clause(s, &mut budget).map_err(|_| INVALID))
            .collect()
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

pub fn may_match_interface(clauses: &[Clause], id: u64) -> bool {
    clauses
        .iter()
        .any(|c| c.quality != Quality::Unacceptable && c.only(id))
}

fn tag_match(q: &Tag, p: &Tag, mode: Relation, budget: &mut MatchBudget) -> capnp::Result<bool> {
    budget.check()?;
    if q.id != p.id {
        return Ok(false);
    }
    match (&q.value, &p.value) {
        (None, _) => Ok(true),
        (_, None) => Ok(mode == Relation::Matches),
        (Some(a), Some(b)) => compare_values(a, b, mode, budget),
    }
}

fn compare(
    q: &Clause,
    p: &Clause,
    mode: Relation,
    budget: &mut MatchBudget,
) -> capnp::Result<bool> {
    budget.check()?;
    for required in &q.tags {
        let mut found = false;
        for offered in &p.tags {
            if tag_match(required, offered, mode, budget)? {
                found = true;
                break;
            }
        }
        if !found {
            return Ok(false);
        }
    }
    Ok(true)
}

fn quality_rank(quality: Quality) -> u8 {
    match quality {
        Quality::Preferred => 2,
        Quality::Acceptable => 1,
        Quality::Unacceptable => 0,
    }
}

// For matches against one provision, eliminate strictly broader query patterns.
// Equal or incomparable patterns break ties by quality, regardless of order.
pub fn best_rule<'a, T>(
    rules: impl IntoIterator<Item = &'a T>,
    covers: impl Fn(&T, &T) -> bool,
    quality: impl Fn(&T) -> Quality,
) -> Option<&'a T> {
    let rules: Vec<_> = rules.into_iter().collect();
    let mut witness = *rules.first()?;
    let common = quality(witness);
    if rules.iter().all(|r| quality(r) == common) {
        if common == Quality::Unacceptable {
            return None;
        }
        // With equal quality any maximal witness suffices. Each replacement
        // strictly narrows the witness, so transitivity preserves maximality.
        for &next in &rules[1..] {
            if covers(witness, next) && !covers(next, witness) {
                witness = next;
            }
        }
        return Some(witness);
    }
    rules
        .iter()
        .copied()
        .filter(|a| !rules.iter().any(|b| covers(a, b) && !covers(b, a)))
        .max_by_key(|r| quality_rank(quality(r)))
        .filter(|r| quality(r) != Quality::Unacceptable)
}

// Keep the undominated matches. The two descriptor lists have independent
// specificity: neither side can compensate for a weaker constraint on the other.
fn classify(
    query: &[Clause],
    provision: &[Clause],
    budget: &mut MatchBudget,
) -> capnp::Result<Option<Quality>> {
    // With one effective quality, specificity cannot change the result. This is
    // the common path for application-provided lists of acceptable descriptors.
    if let Some(first) = query.first() {
        if query.iter().all(|q| q.quality == first.quality)
            && provision.iter().all(|p| p.quality != Quality::Unacceptable)
        {
            if first.quality != Quality::Unacceptable {
                for q in query {
                    for p in provision {
                        if compare(q, p, Relation::Matches, budget)? {
                            return Ok(Some(first.quality));
                        }
                    }
                }
            }
            return Ok(None);
        }
    }
    let frontier = best_pairs(query, provision, budget)?;
    Ok(frontier
        .into_iter()
        .filter(|&(q, p)| pair_rank(&query[q], &provision[p]).0 > 0)
        .map(|(q, _)| query[q].quality)
        .max_by_key(|q| quality_rank(*q)))
}

fn pair_rank(query: &Clause, provision: &Clause) -> (u8, u8) {
    if query.quality == Quality::Unacceptable || provision.quality == Quality::Unacceptable {
        (0, 0)
    } else {
        (quality_rank(query.quality), quality_rank(provision.quality))
    }
}

fn best_pairs(
    query: &[Clause],
    provision: &[Clause],
    budget: &mut MatchBudget,
) -> capnp::Result<Vec<(usize, usize)>> {
    let mut frontier: Vec<(usize, usize)> = Vec::new();
    for (qi, q) in query.iter().enumerate() {
        for (pi, p) in provision.iter().enumerate() {
            if !compare(q, p, Relation::Matches, budget)? {
                continue;
            }
            let mut dominated = false;
            let mut index = 0;
            while index < frontier.len() {
                let (old_q, old_p) = frontier[index];
                let old_covers = (old_q == qi
                    || compare(&query[old_q], q, Relation::Covers, budget)?)
                    && (old_p == pi || compare(&provision[old_p], p, Relation::Covers, budget)?);
                let new_covers = (old_q == qi
                    || compare(q, &query[old_q], Relation::Covers, budget)?)
                    && (old_p == pi || compare(p, &provision[old_p], Relation::Covers, budget)?);
                if new_covers {
                    if old_covers && pair_rank(q, p) > pair_rank(&query[old_q], &provision[old_p]) {
                        frontier[index] = (qi, pi);
                    }
                    dominated = true;
                    break;
                }
                if old_covers {
                    frontier.swap_remove(index);
                } else {
                    index += 1;
                }
            }
            if !dominated {
                frontier.push((qi, pi));
            }
        }
    }
    Ok(frontier)
}

fn interface(id: u64, value: Option<Vec<u8>>) -> Clause {
    Clause {
        quality: Quality::Acceptable,
        tags: vec![Tag {
            id: id.to_string(),
            value,
        }],
    }
}
pub fn interface_quality(query: &[Clause], id: u64) -> Result<Option<Quality>, Error> {
    if !may_match_interface(query, id) {
        return Ok(None);
    }
    classify(query, &[interface(id, None)], &mut MatchBudget::default()).map_err(|_| INVALID)
}

fn advertised(row: &Bson, budget: &mut MatchBudget) -> Result<Clause, Error> {
    budget.check().map_err(|_| INVALID)?;
    let row = row.as_document().ok_or(INVALID)?;
    let quality = match row.get("quality") {
        None => Quality::Acceptable,
        Some(Bson::String(s)) if s == "acceptable" => Quality::Acceptable,
        Some(Bson::String(s)) if s == "preferred" => Quality::Preferred,
        Some(Bson::String(s)) if s == "unacceptable" => Quality::Unacceptable,
        _ => return Err(INVALID),
    };
    let tags = match row.get("tags") {
        None | Some(Bson::Null) => &[][..],
        Some(Bson::Array(tags)) => tags.as_slice(),
        _ => return Err(INVALID),
    };
    let mut parsed = Vec::with_capacity(tags.len());
    for t in tags {
        budget.check().map_err(|_| INVALID)?;
        let t = t.as_document().ok_or(INVALID)?;
        let id = t
            .get_str("id")
            .map_err(|_| INVALID)?
            .parse::<u64>()
            .map_err(|_| INVALID)?;
        let value = match t.get("value") {
            None | Some(Bson::Null) => None,
            Some(Bson::Binary(b)) => {
                super::read_value(&b.bytes)
                    .and_then(|m| m.get_root::<super::Pointer>()?.0.total_size())
                    .map_err(|_| INVALID)?;
                Some(b.bytes.clone())
            }
            _ => return Err(INVALID),
        };
        parsed.push(Tag {
            id: id.to_string(),
            value,
        });
    }
    Ok(Clause {
        quality,
        tags: parsed,
    })
}
fn provisions(advertised_rows: &[Bson], budget: &mut MatchBudget) -> Result<Vec<Clause>, Error> {
    let mut provisions = Vec::new();
    for row in advertised_rows {
        budget.check().map_err(|_| INVALID)?;
        if let Ok(descriptor) = advertised(row, budget) {
            provisions.push(descriptor);
        }
    }
    Ok(provisions)
}

// Store the matching subset once at publication, so a reconnected provider receives
// exactly the same requestInfo. Keep the app's order when preferences tie.
pub fn hosted_request_indices(
    query: &[Clause],
    advertised_rows: &[Bson],
    budget: &mut MatchBudget,
) -> Result<Vec<usize>, Error> {
    let provision = provisions(advertised_rows, budget)?;
    let pairs = best_pairs(query, &provision, budget).map_err(|_| INVALID)?;
    let mut ranks = vec![None; query.len()];
    for (qi, pi) in pairs {
        let rank = pair_rank(&query[qi], &provision[pi]);
        if rank.0 == 0 {
            continue;
        }
        // A broader matching alternative can also be served by this provision.
        // Put the selected most-specific match ahead of these fallback choices.
        for (i, q) in query.iter().enumerate() {
            if q.quality != Quality::Unacceptable
                && compare(q, &query[qi], Relation::Covers, budget).map_err(|_| INVALID)?
                && compare(q, &provision[pi], Relation::Matches, budget).map_err(|_| INVALID)?
            {
                let score = (i == qi, quality_rank(q.quality), rank.1);
                ranks[i] = ranks[i].max(Some(score));
            }
        }
    }
    let mut matches: Vec<_> = ranks
        .into_iter()
        .enumerate()
        .filter_map(|(i, r)| r.map(|r| (i, r)))
        .collect();
    matches.sort_by_key(|(_, r)| std::cmp::Reverse(*r));
    Ok(matches.into_iter().map(|(i, _)| i).collect())
}
pub fn grain_quality(
    query: &[Clause],
    title: &str,
    advertised_rows: &[Bson],
    budget: &mut MatchBudget,
) -> Result<(Option<Quality>, Option<Quality>), Error> {
    let direct = if may_match_interface(query, ui_view::Client::TYPE_ID) {
        let mut message = capnp::message::Builder::new_default();
        message
            .init_root::<ui_view::powerbox_tag::Builder>()
            .set_title(title);
        let descriptor = interface(
            ui_view::Client::TYPE_ID,
            Some(capnp::serialize::write_message_to_words(&message)),
        );
        classify(query, &[descriptor], budget).map_err(|_| INVALID)?
    } else {
        None
    };
    let provisions = provisions(advertised_rows, budget)?;
    let hosted = classify(query, &provisions, budget).map_err(|_| INVALID)?;
    budget.check().map_err(|_| INVALID)?;
    Ok((direct, hosted))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::{doc, spec::BinarySubtype, Binary};

    fn query(tags: Vec<Tag>, quality: Quality) -> Clause {
        Clause { tags, quality }
    }
    fn tag(id: u64, title: Option<&str>) -> Tag {
        Tag {
            id: id.to_string(),
            value: title.map(|s| {
                let mut msg = capnp::message::Builder::new_default();
                msg.init_root::<ui_view::powerbox_tag::Builder>()
                    .set_title(s);
                capnp::serialize::write_message_to_words(&msg)
            }),
        }
    }
    fn provision(tags: &[Tag], quality: &str) -> Bson {
        let tags: Vec<_> = tags
            .iter()
            .map(|t| {
                let mut d = doc! {"id":&t.id};
                if let Some(bytes) = &t.value {
                    d.insert(
                        "value",
                        Binary {
                            subtype: BinarySubtype::Generic,
                            bytes: bytes.clone(),
                        },
                    );
                }
                d
            })
            .collect();
        doc! {"tags":tags,"quality":quality}.into()
    }
    #[test]
    fn provider_request_info_uses_matching_subset_and_best_first_order() {
        use Quality::*;
        let query = [
            (44, Acceptable),
            (1, Acceptable),
            (2, Preferred),
            (3, Unacceptable),
            (4, Acceptable),
        ]
        .map(|(id, q)| query(vec![tag(id, None)], q));
        let ads = [
            (1, "acceptable"),
            (2, "acceptable"),
            (3, "preferred"),
            (4, "preferred"),
        ]
        .map(|(id, q)| provision(&[tag(id, None)], q));
        assert_eq!(
            hosted_request_indices(&query, &ads, &mut MatchBudget::default()).unwrap(),
            [2, 4, 1]
        );
    }
    #[test]
    fn equal_quality_rules_select_a_maximal_witness_in_linear_work() {
        let comparisons = std::cell::Cell::new(0);
        let rules: Vec<_> = (0..64).chain(0..64).collect();
        let witness = best_rule(
            &rules,
            |a, b| {
                comparisons.set(comparisons.get() + 1);
                a <= b
            },
            |_| Quality::Preferred,
        );
        assert_eq!(witness, Some(&63));
        assert!(comparisons.get() <= 2 * rules.len());
    }
    #[test]
    fn wildcard_and_direct_title_match_the_visible_view() {
        let id = ui_view::Client::TYPE_ID;
        let q = [
            query(vec![], Quality::Acceptable),
            query(vec![tag(id, Some("Project"))], Quality::Unacceptable),
        ];
        let mut budget = MatchBudget::default();
        assert_eq!(
            grain_quality(&q, "Project", &[], &mut budget).unwrap(),
            (None, None)
        );
        let hosted = [provision(&[], "preferred")];
        assert_eq!(
            grain_quality(&q, "Renamed", &hosted, &mut budget).unwrap(),
            (Some(Quality::Acceptable), Some(Quality::Acceptable))
        );
        assert_eq!(
            grain_quality(&[], "Renamed", &hosted, &mut budget).unwrap(),
            (None, None)
        );
    }
    #[test]
    fn repeated_ids_match_any_corresponding_tag_and_all_query_tags() {
        let q = [query(
            vec![tag(17, Some("one")), tag(17, Some("two"))],
            Quality::Preferred,
        )];
        let mut budget = MatchBudget::default();
        let hosted = |tags: &[Tag]| {
            grain_quality(
                &q,
                "",
                &[provision(tags, "acceptable")],
                &mut MatchBudget::default(),
            )
            .unwrap()
            .1
        };
        assert_eq!(
            hosted(&[tag(17, Some("two")), tag(17, Some("one"))]),
            Some(Quality::Preferred)
        );
        assert_eq!(hosted(&[tag(17, None)]), Some(Quality::Preferred));
        assert_eq!(hosted(&[tag(17, Some("one"))]), None);
        assert_eq!(hosted(&[tag(19, None)]), None);
        assert_eq!(
            grain_quality(
                &q,
                "",
                &[doc! {"tags":[{"id":"17","value":"invalid"}]}.into()],
                &mut budget
            )
            .unwrap()
            .1,
            None
        );
    }
    #[test]
    fn malformed_advertisements_leave_sibling_descriptors_available() {
        let q = [query(vec![tag(17, Some("project"))], Quality::Acceptable)];
        let bad = Tag {
            id: "17".into(),
            value: Some(vec![0; 3]),
        };
        let ads = [
            provision(&[bad], "acceptable"),
            doc! {"tags":false}.into(),
            provision(&[tag(17, Some("project"))], "acceptable"),
        ];
        assert_eq!(
            grain_quality(&q, "", &ads, &mut MatchBudget::default())
                .unwrap()
                .1,
            Some(Quality::Acceptable)
        );
    }
    #[test]
    fn strict_specificity_precedes_quality_on_both_sides() {
        let broad = tag(17, None);
        let exact = tag(17, Some("one"));
        let q = [
            query(vec![broad.clone()], Quality::Unacceptable),
            query(vec![exact.clone()], Quality::Preferred),
        ];
        let mut budget = MatchBudget::default();
        assert_eq!(
            grain_quality(
                &q,
                "",
                &[provision(std::slice::from_ref(&exact), "acceptable")],
                &mut budget
            )
            .unwrap()
            .1,
            Some(Quality::Preferred)
        );
        let p = [
            provision(&[broad], "preferred"),
            provision(std::slice::from_ref(&exact), "unacceptable"),
        ];
        assert_eq!(grain_quality(&q, "", &p, &mut budget).unwrap().1, None);
        let equally_specific = [
            query(vec![exact.clone()], Quality::Unacceptable),
            query(vec![exact.clone()], Quality::Acceptable),
        ];
        assert_eq!(
            grain_quality(
                &equally_specific,
                "",
                &[provision(&[exact], "preferred")],
                &mut budget
            )
            .unwrap()
            .1,
            Some(Quality::Acceptable)
        );
    }
    #[test]
    fn canceled_worker_abandons_matching() {
        let mut budget = MatchBudget::new(Arc::new(AtomicBool::new(true)));
        let q = [query(vec![], Quality::Acceptable)];
        assert!(grain_quality(&q, "", &[], &mut budget).is_err());
    }
}
