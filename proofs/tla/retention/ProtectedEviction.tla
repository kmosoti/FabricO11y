-------------------------- MODULE ProtectedEviction --------------------------
EXTENDS Naturals

CONSTANT RecheckGrant
VARIABLE state

Generations == 1..3

Init ==
    state = [generation |-> 1, held |-> FALSE, mapped |-> TRUE,
             archive |-> TRUE, publicationPending |-> FALSE,
             source |-> "present", removalSynced |-> FALSE,
             restored |-> 0, intent |-> 0, audits |-> 0,
             locked |-> FALSE, unauthorizedUnlink |-> FALSE]

Acquire ==
    /\ ~state.locked
    /\ state' = [state EXCEPT !.locked = TRUE]

Release ==
    /\ state.locked
    /\ state' = [state EXCEPT !.locked = FALSE]

MutateAuthority ==
    /\ ~state.locked
    /\ state.generation < 3
    /\ state' = [state EXCEPT !.generation = @ + 1, !.held = ~@]

MutateInputs ==
    /\ ~state.locked
    /\ \/ state' = [state EXCEPT !.archive = ~@]
       \/ state' = [state EXCEPT !.mapped = ~@]
       \/ state' = [state EXCEPT !.publicationPending = ~@]
       \/ /\ state.source = "present"
          /\ state' = [state EXCEPT !.source = "substituted"]

Restore ==
    /\ state.locked
    /\ state.mapped
    /\ state.archive
    /\ state' = [state EXCEPT !.restored = state.generation]

CutoverInputs ==
    /\ state.locked
    /\ state.mapped
    /\ state.archive
    /\ ~state.publicationPending
    /\ state.source = "present"
    /\ state.audits = 0

Reserve ==
    /\ CutoverInputs
    /\ ~state.held
    /\ state.restored = state.generation
    /\ state' = [state EXCEPT !.intent = state.restored]

SameGrant == ~state.held /\ state.intent = state.generation

Unlink ==
    /\ CutoverInputs
    /\ state.intent # 0
    /\ (RecheckGrant => SameGrant)
    /\ state' = [state EXCEPT !.source = "absent",
                              !.unauthorizedUnlink = @ \/ ~SameGrant]

SyncRemoval ==
    /\ state.locked
    /\ state.source = "absent"
    /\ state.intent # 0
    /\ state' = [state EXCEPT !.removalSynced = TRUE]

Commit ==
    /\ state.locked
    /\ state.source = "absent"
    /\ state.removalSynced
    /\ state.mapped
    /\ state.archive
    /\ state.intent # 0
    /\ state' = [state EXCEPT !.intent = 0, !.audits = @ + 1]

Crash ==
    /\ state.locked
    /\ \/ state' = [state EXCEPT !.locked = FALSE]
       \/ /\ state.source = "absent"
          /\ ~state.removalSynced
          /\ state' = [state EXCEPT !.locked = FALSE, !.source = "present"]

Next ==
    \/ Acquire \/ Release \/ MutateAuthority \/ MutateInputs \/ Restore
    \/ Reserve \/ Unlink \/ SyncRemoval \/ Commit \/ Crash

Spec == Init /\ [][Next]_state

TypeOk ==
    /\ state.generation \in Generations
    /\ state.held \in BOOLEAN
    /\ state.mapped \in BOOLEAN
    /\ state.archive \in BOOLEAN
    /\ state.publicationPending \in BOOLEAN
    /\ state.source \in {"present", "substituted", "absent"}
    /\ state.removalSynced \in BOOLEAN
    /\ state.restored \in 0..3
    /\ state.intent \in 0..3
    /\ state.audits \in 0..1
    /\ state.locked \in BOOLEAN
    /\ state.unauthorizedUnlink \in BOOLEAN

NoStaleGrantAtUnlink == ~state.unauthorizedUnlink
RemovalAccounted == state.source = "absent" => (state.intent # 0 \/ state.audits = 1)
NoPrematureAudit == state.audits # 0 => (state.source = "absent" /\ state.removalSynced)
NoDuplicateAudit == state.audits <= 1
=============================================================================
