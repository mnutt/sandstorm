import Permissions

/-! A webkey is the recipient of one particular token. Its identifier is that
token's position in the original snapshot, before filtering revoked tokens. -/

namespace Sandstorm

def indexedWebkeys (tokens : List Token) : Bool :=
  tokens.zipIdx.all fun (t, i) =>
    match t.recipient with
    | .account _ => true
    | .webkey k => k == i

variable {tokens : List Token} {grains : List Grain} {grain key : Nat} {p : Permission}

theorem webkey_index (indexed : indexedWebkeys tokens) {t : Token}
    (mem : t ∈ tokens) (recipient : t.recipient = .webkey key) :
    tokens[key]? = some t := by
  obtain ⟨i, hi⟩ := List.mem_iff_getElem?.mp mem
  have check := List.all_eq_true.mp indexed (t, i) (List.mem_zipIdx_iff_getElem?.mpr hi)
  have eq : key = i := by simpa [recipient] using check
  exact eq.symm ▸ hi

/-- A webkey gets exactly the permissions that its live token carries,
its source holds on this grain, and its requirements permit. -/
theorem webkey_iff (indexed : indexedWebkeys tokens) :
    Holds grains (liveShares tokens) ⟨grain, .webkey key, p⟩ ↔
      ∃ t, tokens[key]? = some t ∧ t.grain = grain ∧ t.recipient = .webkey key ∧
        t.revoked = false ∧ p ∈ t.toShare.carries grains ∧
        Holds grains (liveShares tokens) ⟨grain, t.sharer, p⟩ ∧
        ∀ f ∈ t.toShare.guards, Holds grains (liveShares tokens) f := by
  constructor
  · intro h
    generalize eq : (⟨grain, .webkey key, p⟩ : Fact) = f at h
    cases h with
    | root seed => simp [← eq, mem_initial] at seed
    | delegate live allowed source guards =>
      obtain ⟨t, mem, active, rfl⟩ := mem_liveShares.mp live
      obtain ⟨rfl, recipient, rfl⟩ := Fact.mk.inj eq
      exact ⟨t, webkey_index indexed mem recipient.symm, rfl, recipient.symm,
        active, allowed, source, guards⟩
  · rintro ⟨t, lookup, rfl, recipient, active, allowed, source, guards⟩
    rw [← recipient]
    exact .delegate (mem_liveShares.mpr ⟨t, List.mem_of_getElem? lookup, active, rfl⟩)
      allowed source guards

/-- Parent links in the original snapshot, including revoked ancestors. -/
inductive Chain (tokens : List Token) (root : Nat) : Nat → Prop where
  | here : Chain tokens root root
  | child {parent key t} (path : Chain tokens root parent)
      (lookup : tokens[key]? = some t) (link : t.recipient = .webkey key)
      (source : t.sharer = .webkey parent) : Chain tokens root key

/-- Every permission at the end of a chain must hold at every ancestor. -/
theorem Chain.inherited {root : Nat} (path : Chain tokens root key)
    (indexed : indexedWebkeys tokens)
    (h : Holds grains (liveShares tokens) ⟨grain, .webkey key, p⟩) :
    Holds grains (liveShares tokens) ⟨grain, .webkey root, p⟩ := by
  induction path with
  | here => exact h
  | child _ lookup _ source ih =>
    obtain ⟨t, ht, _, _, _, _, incoming, _⟩ := (webkey_iff indexed).mp h
    rw [lookup] at ht
    cases ht
    rw [source] at incoming
    exact ih incoming

private theorem Chain.unavailable {root : Nat} {t : Token} (path : Chain tokens root key)
    (indexed : indexedWebkeys tokens) (lookup : tokens[root]? = some t)
    (revoked : t.revoked = true) :
    ¬Holds grains (liveShares tokens) ⟨grain, .webkey key, p⟩ := by
  intro h
  obtain ⟨_, ht, _, _, active, _⟩ := (webkey_iff indexed).mp (path.inherited indexed h)
  rw [lookup] at ht
  cases ht
  simp [revoked] at active

/-- Revoking an ancestor makes all its descendant webkeys return null. -/
theorem Chain.revoked {root count : Nat} {t : Token} (path : Chain tokens root key)
    (indexed : indexedWebkeys tokens) (lookup : tokens[root]? = some t)
    (revoked : t.revoked = true) :
    forPrincipal (evaluate grains (liveShares tokens)) grain count (.webkey key) = none := by
  simp [forPrincipal, evaluate_iff, path.unavailable indexed lookup revoked]

/-- Even an empty permissionsHeld list requires access to the named webkey.
Other shares to the same recipient may still be usable. -/
theorem Chain.blocks_guard {root : Nat} {t : Token} {s : Share} {r : Requirement}
    (path : Chain tokens root key) (indexed : indexedWebkeys tokens)
    (lookup : tokens[root]? = some t) (revoked : t.revoked = true)
    (required : r ∈ s.requirements) (subject : r.principal = .webkey key) :
    ¬(∀ f ∈ s.guards, Holds grains (liveShares tokens) f) := by
  intro guards
  apply path.unavailable (grain := r.grain) (p := .canAccess) indexed lookup revoked
  exact guards _ (mem_guards.mpr ⟨r, required, rfl, subject.symm, by simp [expand]⟩)

end Sandstorm
