import Std

/-! Atomic single-row writes for one scheduled job. Times are milliseconds.
The first claim reads missing runNumber as zero. A completed one-shot leaves
the system entirely. This model describes the row while it exists. -/

namespace JobClaims

structure Row where
  due : Nat
  runNumber : Nat
  heartbeat : Option Nat
  deriving DecidableEq, Repr

def timeout := 3 * 60 * 1000

def ready (r : Row) (now : Nat) : Bool :=
  r.due < now && match r.heartbeat with
    | none => true
    | some last => last + timeout < now

/-- The worker read a ready row earlier. Its update must still match exactly. -/
def claim (observed current : Row) (now : Nat) : Option Row :=
  if observed = current then
    some { current with runNumber := current.runNumber + 1, heartbeat := some now }
  else none

def owns (worker : Nat) (r : Row) : Bool :=
  worker == r.runNumber && r.heartbeat.isSome

/-- A heartbeat keeps the current run open. A retry or advance clears it. -/
def write (worker : Nat) (r : Row) (due : Nat) (heartbeat : Option Nat) : Row :=
  if owns worker r then { r with due, heartbeat } else r

/-- Any finite sequence of successful claims, heartbeats and releases. Failed
writes make no change. Callers can retain old observations across any of these. -/
inductive Later (start : Row) : Row → Prop where
  | here : Later start start
  | acquire {r observed next now} (prior : Later start r)
      (won : claim observed r now = some next) : Later start next
  | update {r} (prior : Later start r) (worker due beat) :
      Later start (write worker r due beat)

variable {start observed current next last : Row} {now worker : Nat}

theorem Later.monotone (path : Later start last) : start.runNumber ≤ last.runNumber := by
  induction path with
  | here => exact Nat.le_refl _
  | acquire _ won ih =>
    unfold claim at won
    split at won
    · cases won
      exact Nat.le.step ih
    · contradiction
  | update _ _ _ _ ih =>
    unfold write
    split <;> exact ih

/-- A fresh poll cannot select a newly claimed run through the exact timeout
boundary. A heartbeat starting at the claim closes the pre-callback gap. -/
theorem claimed_not_ready (won : claim observed current now = some next)
    {time : Nat} (fresh : time ≤ now + timeout) : ready next time = false := by
  unfold claim at won
  split at won
  · cases won
    simp [ready, Nat.not_lt.mpr fresh]
  · contradiction

/-- Two workers cannot both win using the same observation, even if the
first worker has completed and another retry is already due. -/
theorem claim_once (won : claim observed current now = some next) (later : Later next last)
    (time : Nat) : claim observed last time = none := by
  unfold claim at won
  split at won
  · rename_i eq
    subst observed
    cases won
    have newer : current.runNumber + 1 ≤ last.runNumber := later.monotone
    have distinct : current ≠ last := by intro same; subst last; omega
    simp [claim, distinct]
  · contradiction

/-- A stopped or superseded worker cannot become active again, regardless
of which later heartbeats, retries or new periods occur. -/
theorem retired (path : Later start last) (used : worker ≤ start.runNumber)
    (inactive : owns worker start = false) : owns worker last = false := by
  induction path with
  | here => exact inactive
  | acquire prior won _ =>
    have bound := Nat.le_trans used prior.monotone
    unfold claim at won
    split at won
    · cases won
      simp [owns]
      omega
    · contradiction
  | update prior holder due beat ih =>
    unfold write
    split
    · rename_i active
      simp [owns] at active ih ⊢
      grind
    · exact ih

theorem late_write_ignored (path : Later start last) (used : worker ≤ start.runNumber)
    (inactive : owns worker start = false) (due : Nat) (beat : Option Nat) :
    write worker last due beat = last := by
  simp [write, retired path used inactive]

/-- Two workers read a job. One claims it. The other later observes the row,
then races with a renewal, retry or period advance before attempting takeover. -/
def casesToCheck : List String := Id.run do
  let mut rows := []
  let first : Row := ⟨0, 0, none⟩
  let running := (claim first first 1).getD first
  for elapsed in [0, 60000, timeout - 1, timeout, timeout + 1, 300000] do
    let time := elapsed + 1
    for event in ["wait", "renew", "retry", "advance"] do
      let current := match event with
        | "renew" => write 1 running 0 (some time)
        | "retry" => write 1 running 0 none
        | "advance" => write 1 running 3600000 none
        | _ => running
      let eligible := ready running time
      let takeover := if eligible then claim running current time else none
      let final := takeover.getD current
      rows := s!"{elapsed} {event} {eligible} {takeover.isSome} {owns 1 final}" :: rows
  return rows.reverse

end JobClaims

def main : IO Unit := JobClaims.casesToCheck.forM IO.println
