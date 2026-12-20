import Std

/-! release.sh assigns a block of 1000 build numbers to each branch. -/
namespace BuildNumber

def version (build : Nat) : String :=
  s!"{build / 1000}.{build % 1000}"

theorem decode (branch minor : Nat) (valid : minor < 1000) :
    version (branch * 1000 + minor) = s!"{branch}.{minor}" := by
  have major : (branch * 1000 + minor) / 1000 = branch := by omega
  have low : (branch * 1000 + minor) % 1000 = minor := by omega
  simp [version, major, low]

#guard version 313 == "0.313"
#guard version 1000 == "1.0"

end BuildNumber

def main : IO Unit := do
  for build in [313, 1, 999, 1000, 1001, 1999, 2000, 42456] do
    IO.println s!"{build} {BuildNumber.version build}"
