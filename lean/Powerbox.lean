import Std

/-! Alternative advertised objects and Powerbox queries over atomic tag
values. The concrete Cap'n Proto matcher handles structured tag values. -/
namespace Powerbox

structure Tag where
  id : Nat
  value : Option Nat := none
  deriving DecidableEq

abbrev Tags := List Tag

inductive Quality where
  | unacceptable | acceptable | preferred
  deriving DecidableEq, Repr

structure Query where
  tags : Tags
  quality : Quality
  deriving DecidableEq

def matchTags (q p : Tags) : Bool :=
  q.all fun a => p.any fun b =>
    a.id == b.id && (a.value.isNone || b.value.isNone || a.value == b.value)

/-- Every constraint in the first query occurs in the second, possibly refined. -/
def covers (q r : Tags) : Bool :=
  q.all fun a => r.any fun b =>
    a.id == b.id && (a.value.isNone || a.value == b.value)

theorem covers_sound {q r p : Tags} (broader : covers q r) (hit : matchTags r p) :
    matchTags q p := by
  simp [covers, matchTags] at broader hit ⊢
  intro a ha
  obtain ⟨b, hb, eq, refines⟩ := broader a ha
  obtain ⟨c, hc, same, value⟩ := hit b hb
  exact ⟨c, hc, eq.trans same, by grind⟩

/-- On the provider side an extra tag can satisfy *more* queries. A wildcard
value still accepts more values. Check that every offered tag is covered. -/
def offersAtLeast (broad narrow : Tags) : Bool :=
  narrow.all fun n => broad.any fun b =>
    n.id == b.id && (b.value.isNone || n.value == b.value)

theorem offers_sound {b n q : Tags} (broader : offersAtLeast b n) (hit : matchTags q n) :
    matchTags q b := by
  simp [offersAtLeast, matchTags] at broader hit ⊢
  intro a ha
  obtain ⟨x, hx, eq, value⟩ := hit a ha
  obtain ⟨y, hy, same, refines⟩ := broader x hx
  exact ⟨y, hy, eq.trans same, by grind⟩

def accepts (q : Tags) (ps : List Query) : Bool :=
  ps.any fun p => p.quality != .unacceptable && matchTags q p.tags && !(ps.any fun r =>
    matchTags q r.tags && offersAtLeast p.tags r.tags && !offersAtLeast r.tags p.tags)

theorem no_self_promotion (q : Tags) (ps : List Query) (p : Tags) :
    accepts q (⟨p, .preferred⟩ :: ps) = accepts q (⟨p, .acceptable⟩ :: ps) := by
  simp [accepts]
  rfl

def wins (p : Tags) (qs : List Query) (q : Query) : Bool :=
  matchTags q.tags p && !(qs.any fun r =>
    matchTags r.tags p && covers q.tags r.tags && !covers r.tags q.tags)

def hasQuality (p : Tags) (qs : List Query) (quality : Quality) : Bool :=
  qs.any fun q => q.quality == quality && wins p qs q

def choose (p : Tags) (qs : List Query) : Quality :=
  if hasQuality p qs .preferred then .preferred
  else if hasQuality p qs .acceptable then .acceptable
  else .unacceptable

/-- Rearranging or duplicating alternatives changes neither visibility nor rank. -/
theorem same_options {xs ys : List Query} (same : ∀ q, q ∈ xs ↔ q ∈ ys) (p : Tags) :
    choose p xs = choose p ys := by
  have equal (k : Quality) : hasQuality p xs k = hasQuality p ys k := by
    apply Bool.eq_iff_iff.mpr
    simp [hasQuality, wins, same]
  simp [choose, equal]

theorem more_specific_wins {p : Tags} {broad specific : Query}
    (hit : matchTags specific.tags p) (weaker : covers broad.tags specific.tags)
    (strict : ¬covers specific.tags broad.tags) :
    choose p [broad, specific] = specific.quality := by
  cases h : specific.quality <;> simp [choose, hasQuality, wins, hit, weaker, strict, h]

def patterns : List Tags :=
  [[], [⟨0, none⟩], [⟨0, none⟩, ⟨1, none⟩], [⟨0, none⟩, ⟨1, some 1⟩],
   [⟨1, some 2⟩], [⟨1, some 1⟩, ⟨1, some 2⟩]]

def qualities := [Quality.unacceptable, .acceptable, .preferred]

def casesToCheck : List String := Id.run do
  let mut rows := []
  for (p, i) in patterns.zipIdx do
    for (a, j) in patterns.zipIdx do
      for (b, k) in patterns.zipIdx do
        for x in qualities do
          for y in qualities do
            let alternatives : List Query := [⟨a, x⟩, ⟨b, y⟩]
            let requested := choose p alternatives
            let offered := accepts p alternatives
            rows := s!"{i} {j} {k} {repr x} {repr y} {repr requested} {offered}" :: rows
  return rows.reverse

end Powerbox

def main : IO Unit := Powerbox.casesToCheck.forM IO.println
