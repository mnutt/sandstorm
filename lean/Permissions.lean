import Roles

/-! Permission propagation for a snapshot of private grains.
Grain IDs are positions in the snapshot. Account IDs are shared across grains. -/

namespace Sandstorm

inductive Permission where
  | canAccess
  | app (index : Nat)
  deriving DecidableEq

/-- Account numbers and webkey indices belong to separate namespaces. -/
inductive Principal where
  | account (id : Nat)
  | webkey (index : Nat)
  deriving DecidableEq

structure Fact where
  grain : Nat
  principal : Principal
  permission : Permission
  deriving DecidableEq

structure Requirement where
  grain : Nat
  principal : Principal
  permissions : List Bool
  deriving DecidableEq

structure Share where
  grain : Nat
  sharer : Principal
  recipient : Principal
  roleAssignment : RoleAssignment
  requirements : List Requirement
  deriving DecidableEq

/-- A snapshot includes revoked tokens. Only live shares contribute rules. -/
structure Token extends Share where
  revoked : Bool

def liveShares (tokens : List Token) : List Share :=
  (tokens.filter fun t => !t.revoked).map Token.toShare

theorem mem_liveShares {tokens : List Token} {s : Share} :
    s ∈ liveShares tokens ↔ ∃ t ∈ tokens, t.revoked = false ∧ t.toShare = s := by
  simp [liveShares, and_assoc]

/-- As in forEachPermission, even an empty set includes access to the grain. -/
def expand (bits : List Bool) : List Permission :=
  .canAccess :: ((List.range bits.length).filter fun i => bits[i]?.getD false).map Permission.app

theorem expand_app {bits : List Bool} {i : Nat} :
    .app i ∈ expand bits ↔ bits[i]? = some true := by
  by_cases h : i < bits.length <;> simp [expand, h]

/-- Resolve the assignment against the role table of the shared grain. -/
def Share.carries (s : Share) (grains : List Grain) : List Permission :=
  expand ((grains[s.grain]?.map s.roleAssignment.resolve).getD [])

theorem carries_app_iff {grains : List Grain} {s : Share} {g : Grain} {i : Nat}
    (lookup : grains[s.grain]? = some g) :
    .app i ∈ s.carries grains ↔
      ((s.roleAssignment.choice.base g)[i]? = some true ∨
        s.roleAssignment.addPermissionSet[i]? = some true) ∧
      s.roleAssignment.removePermissionSet[i]? ≠ some true := by
  simp [Share.carries, lookup, expand_app, resolve_iff]

def Share.removing (s : Share) (mask : List Bool) : Share :=
  { s with roleAssignment := s.roleAssignment.removing mask }

private theorem carries_removing {s : Share} {mask : List Bool} {grains : List Grain} :
    (s.removing mask).carries grains ⊆ s.carries grains := by
  intro p hp
  cases p with
  | canAccess => simp [Share.carries, expand]
  | app i =>
    cases h : grains[s.grain]? with
    | none => simp [Share.carries, Share.removing, h, expand] at hp
    | some g =>
      simp [Share.carries, Share.removing, h, expand_app, removing_iff] at hp
      simpa [Share.carries, h, expand_app] using hp.1

def Share.guards (s : Share) : List Fact :=
  s.requirements.flatMap fun r => (expand r.permissions).map (Fact.mk r.grain r.principal)

/-- Expanding requirements preserves the grain and principal named by each requirement. -/
theorem mem_guards {s : Share} {f : Fact} :
    f ∈ s.guards ↔ ∃ r ∈ s.requirements, f.grain = r.grain ∧ f.principal = r.principal ∧
      f.permission ∈ expand r.permissions := by
  constructor
  · intro h
    obtain ⟨r, hr, hf⟩ := List.mem_flatMap.mp h
    obtain ⟨_, hp, rfl⟩ := List.mem_map.mp hf
    exact ⟨r, hr, rfl, rfl, hp⟩
  · rintro ⟨r, hr, grain, principal, hp⟩
    apply List.mem_flatMap.mpr
    refine ⟨r, hr, ?_⟩
    exact List.mem_map.mpr ⟨f.permission, hp, by simp [← grain, ← principal]⟩

def initial (grains : List Grain) : List Fact :=
  grains.zipIdx.flatMap fun (g, id) =>
    (expand (List.replicate g.permissionCount true)).map (Fact.mk id (.account g.owner))

theorem mem_initial {grains : List Grain} {f : Fact} :
    f ∈ initial grains ↔ ∃ g, grains[f.grain]? = some g ∧ f.principal = .account g.owner ∧
      f.permission ∈ expand (List.replicate g.permissionCount true) := by
  constructor
  · intro seed
    obtain ⟨⟨g, id⟩, hg, hf⟩ := List.mem_flatMap.mp seed
    obtain ⟨_, hp, rfl⟩ := List.mem_map.mp hf
    exact ⟨g, List.mem_zipIdx_iff_getElem?.mp hg, rfl, hp⟩
  · rintro ⟨g, hg, owner, hp⟩
    apply List.mem_flatMap.mpr
    refine ⟨(g, f.grain), List.mem_zipIdx_iff_getElem?.mpr hg, ?_⟩
    exact List.mem_map.mpr ⟨f.permission, hp, by simp [← owner]⟩

/-- A finite derivation. A cycle cannot justify itself, even through a requirement. -/
inductive Holds (grains : List Grain) (shares : List Share) : Fact → Prop where
  | root {f} (seed : f ∈ initial grains) : Holds grains shares f
  | delegate {s p} (live : s ∈ shares) (allowed : p ∈ s.carries grains)
      (source : Holds grains shares ⟨s.grain, s.sharer, p⟩)
      (guards : ∀ g ∈ s.guards, Holds grains shares g) :
      Holds grains shares ⟨s.grain, s.recipient, p⟩

variable {grains : List Grain} {shares : List Share} {f : Fact}

/-- Deleting shares cannot grant any fact, even when other shares depend on it. -/
theorem Holds.of_subset {remaining : List Share} (h : Holds grains remaining f)
    (sub : remaining ⊆ shares) : Holds grains shares f := by
  induction h with
  | root seed => exact .root seed
  | delegate live allowed _ _ source guards => exact .delegate (sub live) allowed source guards

/-- Every granted permission is an initial fact for the owner of the same grain. -/
theorem Holds.origin (h : Holds grains shares f) :
    ∃ g, grains[f.grain]? = some g ∧
      (⟨f.grain, .account g.owner, f.permission⟩ : Fact) ∈ initial grains := by
  induction h with
  | root seed =>
    obtain ⟨g, hg, owner, _⟩ := mem_initial.mp seed
    exact ⟨g, hg, by simpa [← owner] using seed⟩
  | delegate _ _ _ _ source _ => exact source

/-- Even across grains, circular requirements need independent support.
If every way to establish a fact in a set depends on another fact in that set,
and none are initial, then no fact in the set can be derived. -/
theorem Holds.unseeded {blocked : Fact → Prop} (h : Holds grains shares f)
    (noSeed : ∀ a ∈ initial grains, ¬blocked a)
    (depends : ∀ s ∈ shares, ∀ p ∈ s.carries grains,
      blocked ⟨s.grain, s.recipient, p⟩ →
        blocked ⟨s.grain, s.sharer, p⟩ ∨ ∃ g ∈ s.guards, blocked g) :
    ¬blocked f := by
  induction h with
  | root seed => exact noSeed _ seed
  | delegate live allowed _ _ source guards =>
    intro target
    rcases depends _ live _ allowed target with src | ⟨g, hg, member⟩
    · exact source src
    · exact guards g hg member

/-- App permissions imply access, so the shell can represent no access with null. -/
theorem Holds.access (h : Holds grains shares f) :
    Holds grains shares ⟨f.grain, f.principal, .canAccess⟩ := by
  induction h with
  | root seed =>
    obtain ⟨g, hg, owner, _⟩ := mem_initial.mp seed
    exact .root (mem_initial.mpr ⟨g, hg, owner, by simp [expand]⟩)
  | delegate live _ _ guards source _ =>
    exact .delegate live (by simp [Share.carries, expand]) source guards

/-- No permission can enter a group without a share carrying it across its boundary. -/
theorem Holds.outside {group : Principal → Prop} (h : Holds grains shares f)
    (outside : ∀ g, grains[f.grain]? = some g → ¬group (.account g.owner))
    (closed : ∀ s ∈ shares, s.grain = f.grain → f.permission ∈ s.carries grains →
      group s.recipient → group s.sharer) : ¬group f.principal := by
  induction h with
  | root seed =>
    obtain ⟨g, hg, owner, _⟩ := mem_initial.mp seed
    rw [owner]
    exact outside g hg
  | delegate live allowed _ _ source _ =>
    exact fun inside => source outside closed (closed _ live rfl allowed inside)

/-! An executable reference evaluator. Each share can fire once per permission. -/

private structure Rule where
  share : Share
  permission : Permission
  deriving DecidableEq

private def rules (grains : List Grain) (shares : List Share) : List Rule :=
  shares.flatMap fun s => (s.carries grains).map (Rule.mk s)

private def Rule.result (r : Rule) : Fact := ⟨r.share.grain, r.share.recipient, r.permission⟩

private def ready (known : List Fact) (r : Rule) : Bool :=
  known.contains ⟨r.share.grain, r.share.sharer, r.permission⟩ && r.share.guards.all known.contains

private def saturate (known : List Fact) (pending : List Rule) : List Fact :=
  match _h : pending.find? (ready known) with
  | none => known
  | some r => saturate (r.result :: known) (pending.erase r)
termination_by pending.length
decreasing_by
  have mem := List.mem_of_find?_eq_some _h
  rw [List.length_erase_of_mem mem]
  have := List.length_pos_of_mem mem
  omega

def evaluate (grains : List Grain) (shares : List Share) : List Fact :=
  saturate (initial grains) (rules grains shares)

private theorem mem_rules {r : Rule} :
    r ∈ rules grains shares ↔ r.share ∈ shares ∧ r.permission ∈ r.share.carries grains := by
  cases r
  simp [rules]

private theorem ready_iff {known : List Fact} {r : Rule} :
    ready known r ↔ (⟨r.share.grain, r.share.sharer, r.permission⟩ : Fact) ∈ known ∧
      ∀ g ∈ r.share.guards, g ∈ known := by
  simp [ready, List.all_eq_true]

private theorem sound (known : List Fact) (pending : List Rule)
    (valid : ∀ g ∈ known, Holds grains shares g)
    (sub : pending ⊆ rules grains shares) :
    ∀ g ∈ saturate known pending, Holds grains shares g := by
  induction known, pending using saturate.induct with
  | case1 known pending stop =>
    rw [saturate, stop]
    exact valid
  | case2 known pending r found ih =>
    rw [saturate, found]
    apply ih _ (List.erase_subset.trans sub)
    obtain ⟨live, allowed⟩ := mem_rules.mp (sub (List.mem_of_find?_eq_some found))
    obtain ⟨source, guards⟩ := ready_iff.mp (List.find?_some found)
    intro g hg
    rcases List.mem_cons.mp hg with rfl | old
    · exact .delegate live allowed (valid _ source) (fun a ha => valid a (guards a ha))
    · exact valid _ old

-- Every rule is still pending or has already contributed its conclusion.
private theorem complete (known : List Fact) (pending : List Rule)
    (seeds : initial grains ⊆ known)
    (covered : ∀ r ∈ rules grains shares, r ∈ pending ∨ r.result ∈ known) :
    ∀ g, Holds grains shares g → g ∈ saturate known pending := by
  induction known, pending using saturate.induct with
  | case1 known pending stop =>
    rw [saturate, stop]
    intro g h
    induction h with
    | root seed => exact seeds seed
    | @delegate s p live allowed _ _ source guards =>
      rcases covered ⟨s, p⟩ (mem_rules.mpr ⟨live, allowed⟩) with left | done
      · exact absurd (ready_iff.mpr ⟨source, guards⟩) (List.find?_eq_none.mp stop _ left)
      · exact done
  | case2 known pending r found ih =>
    rw [saturate, found]
    apply ih (List.subset_cons_of_subset _ seeds)
    intro q hq
    rcases covered q hq with left | done
    · by_cases eq : q = r
      · exact .inr (by simp [eq])
      · exact .inl ((List.mem_erase_of_ne eq).mpr left)
    · exact .inr (List.mem_cons_of_mem _ done)

/-- The executable evaluator returns exactly the facts with finite derivations. -/
theorem evaluate_iff : f ∈ evaluate grains shares ↔ Holds grains shares f := by
  constructor
  · exact sound _ _ (fun _ h => .root h) (List.Subset.refl _) _
  · exact complete _ _ (List.Subset.refl _) (fun _ h => .inl h) _

/-- Additional removals on one share cannot grant a new fact anywhere,
even through other shares whose requirements refer to this grain. -/
theorem restrict_one (before after : List Share) (s : Share) (mask : List Bool) :
    evaluate grains (before ++ s.removing mask :: after) ⊆
      evaluate grains (before ++ s :: after) := by
  intro f hf
  rw [evaluate_iff] at hf ⊢
  induction hf with
  | root seed => exact .root seed
  | delegate live allowed _ _ source guards =>
    simp only [List.mem_append, List.mem_cons] at live
    rcases live with left | rfl | right
    · exact .delegate (List.mem_append_left _ left) allowed source guards
    · exact .delegate (s := s) (by simp) (carries_removing allowed) source guards
    · exact .delegate (List.mem_append_right _ (List.mem_cons_of_mem _ right))
        allowed source guards

/-- Revoking one token cannot add a fact to the recomputed result.
The two lists around the selected token allow identical shares to remain live. -/
theorem revoke_one (before after : List Token) (t : Token) :
    evaluate grains (liveShares (before ++ {t with revoked := true} :: after)) ⊆
      evaluate grains (liveShares (before ++ t :: after)) := by
  intro f hf
  apply evaluate_iff.mpr
  apply (evaluate_iff.mp hf).of_subset
  intro s hs
  obtain ⟨a, ha, live, eq⟩ := mem_liveShares.mp hs
  refine mem_liveShares.mpr ⟨a, ?_, live, eq⟩
  simp only [List.mem_append, List.mem_cons] at ha ⊢
  rcases ha with h | rfl | h
  · exact .inl h
  · contradiction
  · exact .inr (.inr h)

/-- The shell returns null for no access and a permission vector otherwise. -/
def forPrincipal (known : List Fact) (grain count : Nat) (principal : Principal) : Option (List Bool) :=
  if known.contains ⟨grain, principal, .canAccess⟩ then
    some ((List.range count).map fun i => known.contains ⟨grain, principal, .app i⟩)
  else none

variable {grain count i : Nat} {principal : Principal}

theorem access_iff :
    (forPrincipal (evaluate grains shares) grain count principal).isSome ↔
      Holds grains shares ⟨grain, principal, .canAccess⟩ := by
  simp [forPrincipal, evaluate_iff]

theorem bit_iff (declared : i < count) :
    ((forPrincipal (evaluate grains shares) grain count principal).bind (fun bits => bits[i]?)) =
      some true ↔ Holds grains shares ⟨grain, principal, .app i⟩ := by
  unfold forPrincipal
  split
  · simp [List.getElem?_range declared, evaluate_iff]
  · rename_i noAccess
    simp [evaluate_iff] at noAccess
    exact iff_of_false (by simp) (fun h => noAccess h.access)

/-- For a single unconditional share from the owner, the recipient's returned
bit is exactly the one specified by the role and its adjustments. -/
theorem direct_share_iff {s : Share} {g : Grain} (lookup : grains[s.grain]? = some g)
    (owner : s.sharer = .account g.owner) (other : s.recipient ≠ .account g.owner)
    (unconditional : s.requirements = []) (declared : i < g.permissionCount) :
    ((forPrincipal (evaluate grains [s]) s.grain g.permissionCount s.recipient).bind
      (fun bits => bits[i]?)) = some true ↔
      ((s.roleAssignment.choice.base g)[i]? = some true ∨
        s.roleAssignment.addPermissionSet[i]? = some true) ∧
      s.roleAssignment.removePermissionSet[i]? ≠ some true := by
  rw [bit_iff declared, ← carries_app_iff lookup]
  constructor
  · intro h
    generalize eq : (⟨s.grain, s.recipient, .app i⟩ : Fact) = f at h
    cases h with
    | root seed => simp [← eq, mem_initial, lookup, other] at seed
    | delegate live allowed _ _ =>
      have same := congrArg Fact.permission eq
      dsimp at same
      rw [List.mem_singleton.mp live] at allowed
      exact same.symm ▸ allowed
  · intro allowed
    apply Holds.delegate (List.mem_singleton_self _) allowed
    · apply Holds.root
      exact mem_initial.mpr ⟨g, lookup, owner, by
        simp [expand_app, declared]⟩
    · simp [Share.guards, unconditional]

end Sandstorm
