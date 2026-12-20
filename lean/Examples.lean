import Changes

/-! Expected results for the Lean evaluator, checked independently of JavaScript. -/

open Sandstorm

-- Alice owns grain 0, Bob owns grain 1, and Carol is account 2.
private def grains : List Grain := [⟨0, 2, []⟩, ⟨1, 1, []⟩]

private def bits (ps : List Bool) : RoleAssignment := { addPermissionSet := ps }

private def query (shares : List Share) (grain account : Nat) : Option (List Bool) := do
  let g ← grains[grain]?
  forPrincipal (evaluate grains shares) grain g.permissionCount (.account account)

-- Adapted from "membrane requirements loop" in permissions.tests.js.
-- Each person receives a share only if the other already has access.
private def loopShares : List Share :=
  [⟨0, .account 0, .account 1, bits [true, true], [⟨1, .account 0, []⟩]⟩,
   ⟨1, .account 1, .account 0, bits [true], [⟨0, .account 1, []⟩]⟩]

#guard query loopShares 0 1 == none
#guard query loopShares 1 0 == none

-- An independent access-only share is enough to meet an empty requirement.
private def seed : Share := ⟨1, .account 1, .account 0, bits [], []⟩
#guard query (seed :: loopShares) 0 1 == some [true, true]
#guard query (loopShares ++ [seed]) 1 0 == some [true]

-- Carol needs the first bit on grain 1. Access alone, the same bit on
-- grain 0, or a grant to a different account cannot satisfy that condition.
private def guarded : Share := ⟨0, .account 0, .account 2, bits [false, true], [⟨1, .account 2, [true]⟩]⟩
private def grant : Share := ⟨1, .account 1, .account 2, bits [true], []⟩

#guard query [guarded, { grant with roleAssignment := {} }] 0 2 == none
#guard query [guarded, { grant with grain := 0, sharer := .account 0 }] 0 2 == some [true, false]
#guard query [guarded, { grant with recipient := .account 0 }] 0 2 == none
#guard query [guarded, grant] 0 2 == some [false, true]

-- Removing the prerequisite leaves an independent read share intact.
private def readOnly : Share := ⟨0, .account 0, .account 2, bits [true, false], []⟩
#guard query [readOnly, guarded, grant] 0 2 == some [true, true]
#guard query [readOnly, guarded] 0 2 == some [true, false]

-- The two tokens carry identical shares. Revoking one preserves the other.
private def active : Token := ⟨grant, false⟩
private def revoked : Token := ⟨grant, true⟩
#guard query (liveShares [⟨guarded, false⟩, revoked, active]) 0 2 == some [false, true]
#guard query (liveShares [⟨guarded, false⟩, revoked]) 0 2 == none

-- A role table like commonViewInfo in permissions.tests.js. Role IDs are zero-based.
private def doc : Grain := {
  owner := 0, permissionCount := 3
  roles := [
    { permissions := [true, true, true] },
    { permissions := [true, false, false], default := true },
    { permissions := [false, false, true] },
    { permissions := [false, false, false] }
  ]
}

private def shared (a : RoleAssignment) : Option (List Bool) :=
  let share : Share := ⟨0, .account 0, .account 1, a, []⟩
  forPrincipal (evaluate [doc] [share]) 0 doc.permissionCount (.account 1)

#guard shared {} == some [true, false, false]
#guard shared { choice := .allAccess } == some [true, true, true]
#guard shared { choice := .roleId 2 } == some [false, false, true]
#guard shared { choice := .roleId 3 } == some [false, false, false]
#guard shared { addPermissionSet := [false, true], removePermissionSet := [true] } ==
  some [false, true, false]
#guard shared { choice := .roleId 2, addPermissionSet := [true], removePermissionSet := [true] } ==
  some [false, false, true]

-- Both default selection and the order of adjustments matter.
private def twoDefaults : Grain := { doc with
  roles := doc.roles ++ [{ permissions := [false, true, false], default := true }] }
#guard RoleChoice.useDefault.base twoDefaults == [true, false, false]
#guard RoleChoice.useDefault.base ⟨0, 2, []⟩ == []
#guard RoleAssignment.resolve {
  addPermissionSet := [false, true]
  removePermissionSet := [false, false, true]
} ⟨0, 3, []⟩ == [false, true]

-- A share can name a broader role than its sharer holds. The second step
-- still needs the corresponding fact at the source.
private def reshare : List Share :=
  [⟨0, .account 0, .account 1, {}, []⟩, ⟨0, .account 1, .account 2, { choice := .allAccess }, []⟩]
#guard forPrincipal (evaluate [doc] reshare) 0 doc.permissionCount (.account 2) ==
  some [true, false, false]

-- Removing a needed bit on grain 1 withdraws the conditional grant on grain 0.
-- The unrelated read share and the implicit access to grain 1 both survive.
private def reduced : List Share := [readOnly, guarded, grant.removing [true]]
#guard query reduced 0 2 == some [true, false]
#guard query reduced 1 2 == some [false]

-- Role 0 refers to different permission sets on different grains.
private def tables : List Grain := [doc, ⟨1, 2, [{ permissions := [false, true] }]⟩]
private def byId : List Share :=
  [⟨0, .account 0, .account 2, { choice := .roleId 0 }, []⟩,
   ⟨1, .account 1, .account 2, { choice := .roleId 0 }, []⟩]
#guard forPrincipal (evaluate tables byId) 0 3 (.account 2) == some [true, true, true]
#guard forPrincipal (evaluate tables byId) 1 2 (.account 2) == some [false, true]

-- Webkeys are indexed before revocation filtering. The owner account and
-- the first link both have number 0 and must remain distinct.
private def link (fromId : Principal) (id : Nat) (role : RoleChoice) : Token :=
  ⟨⟨0, fromId, .webkey id, { choice := role }, []⟩, false⟩
private def parent := link (.account 0) 0 .allAccess
private def child := link (.webkey 0) 1 (.roleId 2)
private def grandchild := link (.webkey 1) 2 .allAccess
private def closed := { parent with revoked := true }

private def result (ts : List Token) (who : Principal) :=
  forPrincipal (evaluate [doc] (liveShares ts)) 0 doc.permissionCount who

#guard indexedWebkeys [parent, child, grandchild]
#guard !indexedWebkeys [parent, parent]
#guard result [parent, child] (.webkey 0) == some [true, true, true]
#guard result [parent, child] (.webkey 1) == some [false, false, true]
#guard result [parent, child, grandchild] (.webkey 2) == some [false, false, true]
#guard result [closed, child, grandchild] (.account 0) == some [true, true, true]
#guard result [closed, child, grandchild] (.webkey 0) == none
#guard result [closed, child, grandchild] (.webkey 1) == none
#guard result [closed, child, grandchild] (.webkey 2) == none

-- A distinct live link keeps its own position and permissions.
#guard result [closed, link (.account 0) 1 .useDefault] (.webkey 1) == some [true, false, false]

-- A requirement names a webkey, while an independent share grants the default role.
private def needsLink : Token :=
  ⟨⟨0, .account 0, .account 1, { choice := .allAccess }, [⟨0, .webkey 0, []⟩]⟩, false⟩
private def independent : Token := ⟨⟨0, .account 0, .account 1, {}, []⟩, false⟩
#guard result [parent, needsLink] (.account 1) == some [true, true, true]
#guard result [closed, needsLink] (.account 1) == none
#guard result [closed, needsLink, independent] (.account 1) == some [true, false, false]

-- Exercise the general chain theorem on the same three generations.
example : result [closed, child, grandchild] (.webkey 2) = none := by
  have path : Chain [closed, child, grandchild] 0 2 :=
    .child (t := grandchild) (parent := 1)
      (.child (t := child) .here rfl rfl rfl) rfl rfl rfl
  exact path.revoked (t := closed) (by decide) rfl rfl

-- Alternating grains and a revoked link distinguish a token's original index
-- from its column within the grain. Missing cells differ from denied access.
private def interleaved : Snapshot := {
  grains := grains
  accountCount := 2
  shares := [closed, ⟨⟨1, .account 1, .webkey 1, {}, []⟩, false⟩,
             link (.account 0) 2 .allAccess]
}

#guard interleaved.columns 0 == [.account 0, .account 1, .webkey 0, .webkey 2]
#guard interleaved.columns 1 == [.account 0, .account 1, .webkey 1]
#guard interleaved.cell 0 2 == some none
#guard interleaved.cell 0 3 == some (some [true, true])
#guard interleaved.cell 1 2 == some (some [false])
#guard interleaved.cell 1 3 == none

-- Two grants with identical fields still have distinct positions. Revoking
-- the first twice leaves the second live until its own revocation.
private def start : Snapshot := ⟨grains, 3, [⟨guarded, false⟩]⟩
private def duplicateGrants : List Change :=
  [.grant grant, .grant grant, .revoke 1, .revoke 1, .revoke 2]

#guard match start.history duplicateGrants with
  | .ok states =>
    let granted := some (some [false, true])
    states.map (fun s => s.cell 0 2) ==
      [some none, granted, granted, granted, granted, some none]
  | .error _ => false

#guard match start.history [.revoke 1] with
  | .ok _ => false
  | .error _ => true
