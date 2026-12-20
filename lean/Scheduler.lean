import Std

/-! One scheduler poll for one due job. A stale heartbeat reports a lost
attempt before this poll. The initial attempt does not consume a retry. -/
namespace Scheduler

inductive Outcome where
  | success | cancel | failed | disconnected
  deriving DecidableEq, Repr

inductive Action where
  | remove | advance | retry (used : Nat)
  deriving DecidableEq, Repr

def limit := 5

def finish (periodic : Bool) : Action :=
  if periodic then .advance else .remove

def poll (periodic : Bool) (retries : Nat) (stale : Bool) (result : Outcome) : Bool × Action :=
  let used := retries + (if stale then 1 else 0)
  if used > limit then (false, finish periodic)
  else (true, match result with
    | .cancel => .remove
    | .disconnected => if used < limit then .retry (used + 1) else finish periodic
    | _ => finish periodic)

variable {periodic stale : Bool} {retries next : Nat} {result : Outcome}

/-- Only a disconnection can leave the occurrence pending. Each retry
strictly consumes the finite budget, even when the last heartbeat was stale. -/
theorem retry_progress (h : (poll periodic retries stale result).2 = .retry next) :
    result = .disconnected ∧ retries < next ∧ next ≤ limit := by
  cases periodic <;> cases result <;> simp [poll, finish] at h ⊢ <;> grind

theorem one_shot_finished (h : result ≠ .disconnected) :
    (poll false retries stale result).2 = .remove := by
  cases result <;> simp_all [poll, finish] <;> grind

theorem stale_exhausted (h : retries ≥ limit) :
    poll periodic retries true result = (false, finish periodic) := by
  simp [poll, show retries + 1 > limit by omega]

def casesToCheck : List String := Id.run do
  let mut rows := []
  for periodic in [false, true] do
    for retries in List.range (limit + 2) do
      for stale in [false, true] do
        for result in [Outcome.success, .cancel, .failed, .disconnected] do
          let (run, action) := poll periodic retries stale result
          let kind := if periodic then "hourly" else "once"
          let event := match result with
            | .success => "success"
            | .cancel => "cancel"
            | .failed => "failed"
            | .disconnected => "disconnected"
          let expected := match action with
            | .remove => "remove"
            | .advance => "advance"
            | .retry n => s!"retry-{n}"
          rows := s!"{kind} {retries} {stale} {event} {run} {expected}" :: rows
  return rows.reverse

end Scheduler

def main : IO Unit := Scheduler.casesToCheck.forM IO.println
