import Std

/-! Role resolution for the shell's PermissionSet.fromRoleAssignment. -/

namespace Sandstorm

structure Role where
  permissions : List Bool
  default : Bool := false
  deriving DecidableEq

structure Grain where
  owner : Nat
  permissionCount : Nat
  roles : List Role := []
  deriving DecidableEq

inductive RoleChoice where
  | useDefault
  | allAccess
  | roleId (id : Nat)
  deriving DecidableEq

structure RoleAssignment where
  choice : RoleChoice := .useDefault
  addPermissionSet : List Bool := []
  removePermissionSet : List Bool := []
  deriving DecidableEq

def RoleChoice.base (choice : RoleChoice) (g : Grain) : List Bool :=
  match choice with
  | .useDefault => ((g.roles.find? Role.default).map Role.permissions).getD []
  | .allAccess => List.replicate g.permissionCount true
  | .roleId id => (g.roles[id]?.map Role.permissions).getD []

-- Adding can extend the base vector. Removing keeps the current length.
private def addBits : List Bool → List Bool → List Bool
  | [], ys => ys
  | xs, [] => xs
  | x :: xs, y :: ys => (x || y) :: addBits xs ys

private def removeBits : List Bool → List Bool → List Bool
  | [], _ => []
  | xs, [] => xs
  | x :: xs, y :: ys => (x && !y) :: removeBits xs ys

def RoleAssignment.resolve (a : RoleAssignment) (g : Grain) : List Bool :=
  removeBits (addBits (a.choice.base g) a.addPermissionSet) a.removePermissionSet

variable {i : Nat} {g : Grain} {a : RoleAssignment}

private theorem addBits_iff {xs ys : List Bool} :
    (addBits xs ys)[i]? = some true ↔ xs[i]? = some true ∨ ys[i]? = some true := by
  induction xs generalizing ys i with
  | nil => simp [addBits]
  | cons x xs ih =>
    cases ys with
    | nil => simp [addBits]
    | cons y ys => cases i <;> simp [addBits, ih]

private theorem removeBits_iff {xs ys : List Bool} :
    (removeBits xs ys)[i]? = some true ↔ xs[i]? = some true ∧ ys[i]? ≠ some true := by
  induction xs generalizing ys i with
  | nil => simp [removeBits]
  | cons x xs ih =>
    cases ys with
    | nil => simp [removeBits]
    | cons y ys => cases i <;> simp [removeBits, ih]

/-- Missing bits act as false. Removal wins even if the same bit was added. -/
theorem resolve_iff :
    (a.resolve g)[i]? = some true ↔
      ((a.choice.base g)[i]? = some true ∨ a.addPermissionSet[i]? = some true) ∧
      a.removePermissionSet[i]? ≠ some true := by
  rw [RoleAssignment.resolve, removeBits_iff, addBits_iff]

/-- Keep the existing exclusions when an additional mask is applied. -/
def RoleAssignment.removing (a : RoleAssignment) (mask : List Bool) : RoleAssignment :=
  { a with removePermissionSet := addBits a.removePermissionSet mask }

theorem removing_iff {mask : List Bool} :
    ((a.removing mask).resolve g)[i]? = some true ↔
      (a.resolve g)[i]? = some true ∧ mask[i]? ≠ some true := by
  simp [resolve_iff, RoleAssignment.removing, addBits_iff, not_or, and_assoc]

theorem allAccess_iff :
    (RoleChoice.allAccess.base g)[i]? = some true ↔ i < g.permissionCount := by
  simp [RoleChoice.base, List.getElem?_replicate]

theorem roleId_iff {id : Nat} :
    ((RoleChoice.roleId id).base g)[i]? = some true ↔
      ∃ r, g.roles[id]? = some r ∧ r.permissions[i]? = some true := by
  cases h : g.roles[id]? <;> simp [RoleChoice.base, h]

theorem first_default {before after : List Role} {r : Role}
    (roles : g.roles = before ++ r :: after)
    (earlier : ∀ prev ∈ before, prev.default = false)
    (selected : r.default = true) :
    RoleChoice.useDefault.base g = r.permissions := by
  have noneBefore : before.find? Role.default = none := by
    simpa [List.find?_eq_none] using earlier
  simp [RoleChoice.base, roles, List.find?_append, noneBefore, selected]

theorem no_default (h : ∀ r ∈ g.roles, r.default = false) :
    RoleChoice.useDefault.base g = [] := by
  have absent : g.roles.find? Role.default = none := by
    simpa [List.find?_eq_none] using h
  simp [RoleChoice.base, absent]

end Sandstorm
