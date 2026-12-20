import Snapshot

/-! Sequential changes to the sharing graph. The position of a token is stable
throughout the history, including after revocation. -/

namespace Sandstorm

inductive Change where
  | grant (share : Share)
  | revoke (index : Nat)

namespace Snapshot

def grant (s : Snapshot) (a : Share) : Snapshot :=
  { s with shares := s.shares ++ [⟨a, false⟩] }

private def markRevoked (t : Token) : Token := { t with revoked := true }

def revoke (s : Snapshot) (i : Nat) : Snapshot :=
  { s with shares := s.shares.modify i markRevoked }

def step (s : Snapshot) : Change → Except String Snapshot
  | .grant a => .ok (s.grant a)
  | .revoke i =>
    if i < s.shares.length then .ok (s.revoke i)
    else .error s!"no share at index {i} in a list of length {s.shares.length}"

/-- Include the starting state and every intermediate state, even repeated ones. -/
def history (s : Snapshot) : List Change → Except String (List Snapshot)
  | [] => .ok [s]
  | change :: rest => do
    let next ← s.step change
    return s :: (← next.history rest)

private theorem history_cons {s : Snapshot} {change : Change} {rest : List Change}
    {states : List Snapshot} (ok : s.history (change :: rest) = .ok states) :
    ∃ next tail, s.step change = .ok next ∧ next.history rest = .ok tail ∧ states = s :: tail := by
  simp only [history] at ok
  cases h : s.step change with
  | error => simp [h, bind, Except.bind] at ok
  | ok next =>
    cases n : next.history rest with
    | error => simp [h, n, bind, Except.bind] at ok
    | ok tail =>
      simp [h, n, bind, Except.bind, pure, Except.pure] at ok
      exact ⟨next, tail, rfl, n, ok.symm⟩

theorem history_length {s : Snapshot} {changes : List Change} {states : List Snapshot}
    (ok : s.history changes = .ok states) : states.length = changes.length + 1 := by
  induction changes generalizing s states with
  | nil => simp [history] at ok; subst states; rfl
  | cons change rest ih =>
    obtain ⟨_, _, _, tail, rfl⟩ := history_cons ok
    simp [ih tail]

variable (s : Snapshot) (a : Share) {i j id column : Nat}

/-- A new grant preserves all previously derivable permissions. -/
theorem grant_preserves :
    evaluate s.grains (liveShares s.shares) ⊆
      evaluate s.grains (liveShares (s.grant a).shares) := by
  intro f hf
  apply evaluate_iff.mpr
  apply (evaluate_iff.mp hf).of_subset
  simp [grant, liveShares]

/-- A revocation cannot add a fact, including on other grains. -/
theorem revoke_subset (h : i < s.shares.length) :
    evaluate s.grains (liveShares (s.revoke i).shares) ⊆
      evaluate s.grains (liveShares s.shares) := by
  obtain ⟨before, t, after, old, _, new⟩ := List.exists_of_modify markRevoked h
  unfold revoke
  simp only [new]
  rw [old]
  exact revoke_one before after t

/-- If the same share occurs twice, removing one copy preserves every fact.
This also applies to facts derived through other grants or requirements. -/
theorem revoke_duplicate {t : Token} (left : s.shares[i]? = some t)
    (right : s.shares[j]? = some t) (distinct : i ≠ j) (f : Fact) :
    f ∈ evaluate s.grains (liveShares (s.revoke i).shares) ↔
      f ∈ evaluate s.grains (liveShares s.shares) := by
  refine ⟨fun h => s.revoke_subset (List.getElem?_eq_some_iff.mp left).choose h, ?_⟩
  intro hf
  apply evaluate_iff.mpr
  apply (evaluate_iff.mp hf).of_subset
  intro share live
  obtain ⟨u, hu, active, eq⟩ := mem_liveShares.mp live
  refine mem_liveShares.mpr ⟨u, ?_, active, eq⟩
  obtain ⟨k, hk⟩ := List.mem_iff_getElem?.mp hu
  by_cases matchIndex : i = k
  · subst k
    rw [left] at hk
    cases hk
    apply List.mem_of_getElem? (i := j)
    simp [revoke, right, distinct]
  · apply List.mem_of_getElem? (i := k)
    simp [revoke, hk, matchIndex]

theorem revoke_idempotent : (s.revoke i).revoke i = s.revoke i := by
  simp only [revoke, List.modify_modify_eq]
  rfl

theorem revoke_commutes : (s.revoke i).revoke j = (s.revoke j).revoke i := by
  by_cases h : i = j
  · subst j; rfl
  · simp only [revoke, List.modify_modify_ne markRevoked markRevoked s.shares h]

theorem revoke_columns (h : i < s.shares.length) :
    (s.revoke i).columns id = s.columns id := by
  obtain ⟨before, t, after, old, _, new⟩ := List.exists_of_modify markRevoked h
  simp only [columns, webkeys, revoke, new]
  simp only [old, List.filterMap_append,
    List.filterMap_cons, markRevoked]

/-- Adding a link may append a column, but cannot move any previous one. -/
theorem grant_column {p : Principal} (h : (s.columns id)[column]? = some p) :
    ((s.grant a).columns id)[column]? = some p := by
  have bound := (List.getElem?_eq_some_iff.mp h).choose
  simp only [columns, webkeys, grant, List.filterMap_append, List.map_append,
    ← List.append_assoc]
  exact (List.getElem?_append_left bound).trans h

/-- A column selected before a history still denotes the same principal in
every intermediate state. This lets callers compare answers by position. -/
theorem history_column {changes : List Change} {states : List Snapshot} {p : Principal}
    (ok : s.history changes = .ok states) (subject : (s.columns id)[column]? = some p) :
    ∀ state ∈ states, (state.columns id)[column]? = some p := by
  induction changes generalizing s states with
  | nil =>
    simp [history] at ok
    subst states
    simpa using subject
  | cons change rest ih =>
    obtain ⟨next, _, applied, tail, rfl⟩ := history_cons ok
    refine List.forall_mem_cons.mpr ⟨subject, ih next tail ?_⟩
    cases change with
    | grant a =>
      cases applied
      exact s.grant_column a subject
    | revoke i =>
      simp only [step] at applied
      split at applied
      · rename_i valid
        cases applied
        rw [s.revoke_columns valid]
        exact subject
      · contradiction

/-- Revoking a newly appended share immediately restores every previous answer.
This includes permissions on other grains that depended on the new grant.
A new webkey's column remains present, so compare only the original columns. -/
theorem revoke_grant_restores {g : Grain} {p : Principal}
    (grain : s.grains[id]? = some g) (subject : (s.columns id)[column]? = some p) :
    ((s.grant a).revoke s.shares.length).cell id column = s.cell id column := by
  have valid : s.shares.length < (s.grant a).shares.length := by simp [grant]
  have same : (((s.grant a).revoke s.shares.length).columns id)[column]? = some p := by
    rw [revoke_columns _ valid]
    exact s.grant_column a subject
  rw [cell_eq (s := (s.grant a).revoke s.shares.length) grain same, cell_eq grain subject]
  simp [revoke, grant, List.modify_eq_take_drop, liveShares, markRevoked]

end Snapshot
end Sandstorm
