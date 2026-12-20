import Lean.Data.Json
import Changes

open Lean Sandstorm

instance : FromJson Principal where
  fromJson? j := do
    match j with
    | .num _ => return .account (← j.getNat?)
    | _ => return .webkey (← j.getObjValAs? _ "webkey")

instance : FromJson Requirement where
  fromJson? j := do
    let obj ← j.getObj?
    let principal ← match obj.get? "account", obj.get? "webkey" with
      | some a, none => pure (Principal.account (← a.getNat?))
      | none, some k => pure (Principal.webkey (← k.getNat?))
      | _, _ => throw "expected one requirement subject, account or webkey"
    return {
      grain := ← j.getObjValAs? _ "grain"
      principal
      permissions := ← j.getObjValAs? _ "permissions"
    }

instance : FromJson Role where
  fromJson? j := do
    return {
      permissions := ← j.getObjValAs? _ "permissions"
      default := (← j.getObjValAs? (Option Bool) "default").getD false
    }

instance : FromJson Grain where
  fromJson? j := do
    return {
      owner := ← j.getObjValAs? _ "owner"
      permissionCount := ← j.getObjValAs? _ "permissionCount"
      roles := (← j.getObjValAs? (Option (List Role)) "roles").getD []
    }

instance : FromJson RoleAssignment where
  fromJson? j := do
    let obj ← j.getObj?
    let choice ← match obj.get? "none", obj.get? "allAccess", obj.get? "roleId" with
      | some .null, none, none => pure RoleChoice.useDefault
      | none, some .null, none => pure RoleChoice.allAccess
      | none, none, some id => pure (RoleChoice.roleId (← id.getNat?))
      | _, _, _ => throw "expected exactly one of none, allAccess or roleId"
    return {
      choice
      addPermissionSet := (← j.getObjValAs? (Option (List Bool)) "addPermissionSet").getD []
      removePermissionSet := (← j.getObjValAs? (Option (List Bool)) "removePermissionSet").getD []
    }

instance : FromJson Token where
  fromJson? j := do
    -- Older snapshots used "permissions" for additions to the default role.
    let role ← j.getObjValAs? (Option RoleAssignment) "roleAssignment"
    let bits ← j.getObjValAs? (Option (List Bool)) "permissions"
    let assignment ← match role, bits with
      | some _, some _ => throw "specify either roleAssignment or permissions"
      | some a, none => pure a
      | none, extra => pure { addPermissionSet := extra.getD [] }
    return {
      grain := ← j.getObjValAs? _ "grain"
      sharer := ← j.getObjValAs? _ "sharer"
      recipient := ← j.getObjValAs? _ "recipient"
      roleAssignment := assignment
      requirements := ← j.getObjValAs? _ "requirements"
      revoked := ← j.getObjValAs? _ "revoked"
    }

deriving instance FromJson for Snapshot

abbrev PermissionTable := List (List (Option (List Bool)))

def checkedResults (snapshot : Snapshot) : Except String PermissionTable := do
  unless indexedWebkeys snapshot.shares do
    throw "a webkey recipient must use its zero-based position in shares"
  return snapshot.results

instance : FromJson Change where
  fromJson? j := do
    let obj ← j.getObj?
    match obj.get? "grant", obj.get? "revoke" with
    | some grant, none =>
      let t : Token ← fromJson? grant
      if t.revoked then throw "a new grant must have revoked set to false"
      return .grant t.toShare
    | none, some index => return .revoke (← index.getNat?)
    | _, _ => throw "expected exactly one of grant or revoke"

structure Scenario where
  snapshot : Snapshot
  changes : List Change
  deriving FromJson

def scenarioResults (scenario : Scenario) : Except String (List PermissionTable) := do
  let states ← scenario.snapshot.history scenario.changes
  states.mapM checkedResults

def main (args : List String) : IO Unit := do
  let input ← IO.ofExcept (Json.parse (← (← IO.getStdin).readToEnd))
  match args with
  | [] =>
    let snapshots : List Snapshot ← IO.ofExcept (fromJson? input)
    let output ← IO.ofExcept (snapshots.mapM checkedResults)
    IO.println (toJson output).compress
  | ["--history"] =>
    let scenarios : List Scenario ← IO.ofExcept (fromJson? input)
    let output ← IO.ofExcept (scenarios.mapM scenarioResults)
    IO.println (toJson output).compress
  | _ => throw (IO.userError "usage: permissions [--history]")
