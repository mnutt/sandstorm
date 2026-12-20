import Lean

/-! The Meteor shell stores package versions, saved references, and usage in
separate records. Model the effects of successful writes. A stale reader can
attempt a write, but only a successful removal owns its side effects. -/
namespace GrainLifecycle

-- An upgrade selects a package. Only the app knows the format of its data.
structure Package where
  id : Nat
  version : Nat
  deriving DecidableEq

def canRestore (target : Package) (sourceVersion : Nat) : Bool :=
  decide (sourceVersion ≤ target.version)

def eligible (target current : Package) : Bool :=
  canRestore target current.version && current.id != target.id

def upgrade (target current : Package) : Package :=
  if eligible target current then target else current

theorem upgrade_once (target current : Package) :
    upgrade target (upgrade target current) = upgrade target current := by
  unfold upgrade
  split <;> simp_all [eligible]

theorem no_downgrade (target current : Package) :
    current.version ≤ (upgrade target current).version := by
  unfold upgrade
  split <;> simp_all [eligible, canRestore]

-- There is no requirement to run an intermediate release.
theorem direct_upgrade {target current : Package} (older : current.version ≤ target.version)
    (different : current.id ≠ target.id) : upgrade target current = target := by
  simp [upgrade, eligible, canRestore, older, different]

-- Keys identify saved rows, not the objects they point at. A row can be
-- released independently even when two keys refer to the same app object.
structure References where
  keys : List Nat
  restarts : Nat
  deriving DecidableEq

def release (s : References) (key : Nat) : References :=
  ⟨s.keys.filter (· != key), s.restarts + if key ∈ s.keys then 1 else 0⟩

theorem release_once (s : References) (k : Nat) :
    release (release s k) k = release s k := by
  simp [release, List.filter_filter]

theorem independent {k other : Nat} (s : References) (hne : other ≠ k) :
    other ∈ (release s k).keys ↔ other ∈ s.keys := by
  simp [release, hne]

theorem releases_commute (s : References) (k j : Nat) :
    release (release s k) j = release (release s j) k := by
  by_cases h : k = j
  · rw [h]
  · simp [release, List.filter_filter, Bool.and_comm, h, Ne.symm h, Nat.add_right_comm]

def alive (objectOf : Nat → Nat) (s : References) (obj : Nat) : Bool :=
  s.keys.any (fun k => objectOf k == obj)

theorem alive_after_release (objectOf : Nat → Nat) (s : References) (obj k : Nat) :
    alive objectOf (release s k) obj ↔ ∃ j ∈ s.keys, j ≠ k ∧ objectOf j = obj := by
  simp [alive, release]

structure Account where
  usage : Nat
  grainSize : Option Nat
  deletions : Nat
  deriving DecidableEq

def finishDelete (a : Account) : Account :=
  match a.grainSize with
  | none => a
  | some size => ⟨a.usage - size, none, a.deletions + 1⟩

theorem delete_once (a : Account) : finishDelete (finishDelete a) = finishDelete a := by
  cases h : a.grainSize <;> simp [finishDelete, h]

theorem usage_preserved (a : Account) (size : Nat) (present : a.grainSize = some size)
    (enough : size ≤ a.usage) : (finishDelete a).usage + size = a.usage := by
  simp [finishDelete, present, Nat.sub_add_cancel enough]

open Lean

def versions : List Nat := [0, 1, 2, 3, 4, 5, 2147483648, 4294967295]

def versionCases : List Json :=
  versions.flatMap fun version =>
  versions.map fun source =>
  let target : Package := ⟨1, version⟩
  let current : Package := ⟨0, source⟩
  Json.mkObj [("version", toJson version), ("source", toJson source),
    ("restore", toJson (canRestore target source)),
    ("upgrade", toJson (eligible target current)),
    ("retry", toJson (eligible target (upgrade target current)))]

def referenceCases : List Json :=
  let ids := [0, 1, 2]
  (List.range 8).flatMap fun mask =>
  let keys := ids.filter (mask.testBit ·)
  ids.flatMap fun a =>
  ids.flatMap fun b =>
  ids.map fun c =>
  let steps := [a, b, c]
  let objectOf := fun (key : Nat) => if key < 2 then 0 else 1
  let initial : References := ⟨keys, 0⟩
  let result := steps.foldl release initial
  let dismissed := [0, 1].filter fun obj => alive objectOf initial obj && !alive objectOf result obj
  Json.mkObj [("keys", toJson keys), ("steps", toJson steps),
    ("remaining", toJson result.keys), ("restarts", toJson result.restarts),
    ("dismissed", toJson dismissed)]

def deletionCases : List Json :=
  [0, 1, 30, 100].flatMap fun size =>
  [1, 2, 3].map fun count =>
  let result := (List.range count).foldl (fun s _ => finishDelete s) ⟨100, some size, 0⟩
  Json.mkObj [("size", toJson size), ("count", toJson count),
    ("usage", toJson result.usage), ("deletions", toJson result.deletions)]

def suite := Json.mkObj [("versions", toJson versionCases), ("references", toJson referenceCases),
                         ("deletions", toJson deletionCases)]

end GrainLifecycle

def main : IO Unit := IO.println GrainLifecycle.suite.compress
