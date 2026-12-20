import Webkeys

/-! Public query order and results for a snapshot of private grains. -/

namespace Sandstorm

structure Snapshot where
  grains : List Grain
  accountCount : Nat
  shares : List Token

namespace Snapshot

/-- Keep revoked links in the result, in their original share order. -/
def webkeys (s : Snapshot) (grain : Nat) : List Nat :=
  s.shares.filterMap fun t =>
    match t.recipient with
    | .webkey k => if t.grain == grain then some k else none
    | .account _ => none

def columns (s : Snapshot) (grain : Nat) : List Principal :=
  (List.range s.accountCount).map Principal.account ++ (s.webkeys grain).map Principal.webkey

/-- The complete table returned by the executable, before JSON encoding. -/
def results (s : Snapshot) : List (List (Option (List Bool))) :=
  let known := evaluate s.grains (liveShares s.shares)
  s.grains.zipIdx.map fun (grain, id) =>
    (s.columns id).map (forPrincipal known id grain.permissionCount)

variable {s : Snapshot} {id column key : Nat} {g : Grain} {p : Principal}

theorem account_column (h : column < s.accountCount) :
    (s.columns id)[column]? = some (.account column) := by
  simp [columns, List.getElem?_append, h]

/-- Webkey columns come from exactly this grain's link recipients,
including those whose tokens have since been revoked. -/
theorem mem_webkeys (indexed : indexedWebkeys s.shares) :
    key ∈ s.webkeys id ↔ ∃ t, s.shares[key]? = some t ∧ t.grain = id ∧
      t.recipient = .webkey key := by
  rw [webkeys, List.mem_filterMap]
  constructor
  · rintro ⟨t, ht, hk⟩
    cases recipient : t.recipient with
    | account a => simp [recipient] at hk
    | webkey k =>
      simp [recipient] at hk
      obtain ⟨hg, rfl⟩ := hk
      exact ⟨t, webkey_index indexed ht recipient, hg, recipient⟩
  · rintro ⟨t, ht, hg, hk⟩
    exact ⟨t, List.mem_of_getElem? ht, by simp [hg, hk]⟩

theorem webkey_column (h : (s.webkeys id)[column]? = some key) :
    (s.columns id)[s.accountCount + column]? = some (.webkey key) := by
  simp [columns, List.getElem?_append, h]

/-- The outer option distinguishes a missing cell from a present cell reporting no access. -/
def cell (s : Snapshot) (id column : Nat) : Option (Option (List Bool)) :=
  s.results[id]?.bind fun row => row[column]?

theorem cell_eq (grain : s.grains[id]? = some g) (subject : (s.columns id)[column]? = some p) :
    s.cell id column = some (forPrincipal (evaluate s.grains (liveShares s.shares))
      id g.permissionCount p) := by
  simp [cell, results, List.getElem?_zipIdx, grain, subject]

/-- A declared query always has an answer. Its access flag, width and individual
bits agree with the declarative rules for the selected grain and principal. -/
theorem cell_spec (grain : s.grains[id]? = some g) (subject : (s.columns id)[column]? = some p) :
    ∃ answer, s.cell id column = some answer ∧
      (answer.isSome ↔ Holds s.grains (liveShares s.shares) ⟨id, p, .canAccess⟩) ∧
      (∀ bits, answer = some bits → bits.length = g.permissionCount) ∧
      ∀ i, i < g.permissionCount →
        (answer.bind (fun bits => bits[i]?) = some true ↔
          Holds s.grains (liveShares s.shares) ⟨id, p, .app i⟩) := by
  refine ⟨_, cell_eq grain subject, access_iff, ?_, fun _ declared => bit_iff declared⟩
  intro bits h
  unfold forPrincipal at h
  split at h
  · cases h
    simp
  · contradiction

end Snapshot
end Sandstorm
