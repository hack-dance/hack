--------------------------- MODULE UpgradeHome -----------------------------
EXTENDS Naturals, FiniteSets
CONSTANT FreshHome
VARIABLES selected, installed, published, pending, owner, mapping
vars == <<selected, installed, published, pending, owner, mapping>>
Versions == 1..4
\* Two older releases with independently populated homes and checkout mappings.
Init == /\ selected \in 1..2
        /\ installed = 1..2 /\ published = installed /\ pending = 0
        /\ owner = [v \in Versions |-> IF v <= 2 THEN v ELSE 0]
        /\ mapping = owner

\* Under the exclusive manager lock, after the selected home is quiescent.
Publish(v) ==
    /\ pending = 0 /\ v \in Versions \ published /\ v > selected
    /\ owner' = [owner EXCEPT ![v] = IF FreshHome THEN v ELSE owner[selected]]
    /\ mapping' = [mapping EXCEPT ![v] = mapping[selected]]
    /\ published' = published \cup {v} /\ pending' = v
    /\ UNCHANGED <<selected, installed>>

Commit == /\ pending # 0 /\ selected' = pending
          /\ installed' = installed \cup {pending} /\ pending' = 0
          /\ UNCHANGED <<published, owner, mapping>>
Crash == /\ pending # 0 /\ pending' = 0
         /\ UNCHANGED <<selected, installed, published, owner, mapping>>
Select(v) == /\ pending = 0 /\ v \in installed /\ selected' = v
             /\ UNCHANGED <<installed, published, pending, owner, mapping>>
Next == Commit \/ Crash \/ (\E v \in Versions : Publish(v) \/ Select(v))
Spec == Init /\ [][Next]_vars
RetainsMapping == /\ selected \in installed /\ installed \subseteq published
                  /\ owner[selected] = mapping[selected]
============================================================================
