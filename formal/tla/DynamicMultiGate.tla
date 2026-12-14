------------------------ MODULE DynamicMultiGate ------------------------
EXTENDS Naturals, FiniteSets

(* Dynamic multi-gate verification for git-mq + bazel-delta.
   Impact analysis partitions a batch's targets into a non-empty or empty
   subset of executor legs (e.g. linux, windows). Each active leg executes
   independently with its own BEP summary and bounded transient retries.
   A permanent failure on any leg cancels remaining in-flight legs; the
   batch passes iff every active leg passes. *)

CONSTANTS Legs, MaxRetries

VARIABLES activeLegs, legState, attempts, verdict

vars == <<activeLegs, legState, attempts, verdict>>

LegStates == {"idle", "pending", "running", "passed", "failed", "cancelled"}
Verdicts  == {"open", "passed", "failed"}

TypeOK ==
    /\ activeLegs \subseteq Legs
    /\ legState \in [Legs -> LegStates]
    /\ attempts \in [Legs -> 0..MaxRetries]
    /\ verdict \in Verdicts

Init ==
    /\ activeLegs \in SUBSET Legs
    /\ legState = [l \in Legs |-> IF l \in activeLegs THEN "pending" ELSE "idle"]
    /\ attempts = [l \in Legs |-> 0]
    /\ verdict = "open"

(* Start a pending leg on its assigned executor. *)
StartLeg(l) ==
    /\ verdict = "open"
    /\ l \in activeLegs
    /\ legState[l] = "pending"
    /\ legState' = [legState EXCEPT ![l] = "running"]
    /\ UNCHANGED <<activeLegs, attempts, verdict>>

(* Leg succeeds and writes its own BEP summary. *)
PassLeg(l) ==
    /\ verdict = "open"
    /\ l \in activeLegs
    /\ legState[l] = "running"
    /\ legState' = [legState EXCEPT ![l] = "passed"]
    /\ UNCHANGED <<activeLegs, attempts, verdict>>

(* Transient RBE/network failure: retry ONLY this leg without disturbing siblings. *)
TransientRetryLeg(l) ==
    /\ verdict = "open"
    /\ l \in activeLegs
    /\ legState[l] = "running"
    /\ attempts[l] < MaxRetries
    /\ attempts' = [attempts EXCEPT ![l] = @ + 1]
    /\ legState' = [legState EXCEPT ![l] = "pending"]
    /\ UNCHANGED <<activeLegs, verdict>>

(* Permanent failure on leg l (either non-transient or retries exhausted). *)
FailLeg(l) ==
    /\ verdict = "open"
    /\ l \in activeLegs
    /\ legState[l] = "running"
    /\ legState' = [legState EXCEPT ![l] = "failed"]
    /\ UNCHANGED <<activeLegs, attempts, verdict>>

(* Fail-fast: once any active leg has failed, cancel any remaining pending/running leg. *)
CancelSibling(l) ==
    /\ verdict = "open"
    /\ \E f \in activeLegs : legState[f] = "failed"
    /\ l \in activeLegs
    /\ legState[l] \in {"pending", "running"}
    /\ legState' = [legState EXCEPT ![l] = "cancelled"]
    /\ UNCHANGED <<activeLegs, attempts, verdict>>

(* Commit batch verdict once all active legs have settled (or fail-fast once any failed
   and no other leg is still pending/running). *)
CommitPass ==
    /\ verdict = "open"
    /\ \A l \in activeLegs : legState[l] = "passed"
    /\ verdict' = "passed"
    /\ UNCHANGED <<activeLegs, legState, attempts>>

CommitFail ==
    /\ verdict = "open"
    /\ \E f \in activeLegs : legState[f] = "failed"
    /\ \A l \in activeLegs : legState[l] \in {"passed", "failed", "cancelled"}
    /\ verdict' = "failed"
    /\ UNCHANGED <<activeLegs, legState, attempts>>

Next ==
    \/ \E l \in Legs :
         StartLeg(l) \/ PassLeg(l) \/ TransientRetryLeg(l) \/ FailLeg(l) \/ CancelSibling(l)
    \/ CommitPass
    \/ CommitFail
    \/ (verdict /= "open" /\ UNCHANGED vars)

Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

(* Safety invariants *)
InactiveNeverRuns ==
    \A l \in Legs \ activeLegs : legState[l] = "idle" /\ attempts[l] = 0

PassRequiresAllActiveLegs ==
    verdict = "passed" => \A l \in activeLegs : legState[l] = "passed"

FailRequiresAtLeastOneFailedLeg ==
    verdict = "failed" => \E l \in activeLegs : legState[l] = "failed"

NoOrphanRunningAfterVerdict ==
    verdict /= "open" => \A l \in activeLegs : legState[l] \notin {"pending", "running"}

(* Liveness: every batch eventually reaches a terminal verdict. *)
EventualVerdict == <>(verdict \in {"passed", "failed"})

=========================================================================
