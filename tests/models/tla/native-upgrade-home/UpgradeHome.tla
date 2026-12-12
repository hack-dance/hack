--------------------------- MODULE UpgradeHome -----------------------------
EXTENDS Naturals, FiniteSets
CONSTANTS FreshHome, SaveCreator
VARIABLES selected, installed, published, pending, owner, mapping, saved, staged
vars == <<selected, installed, published, pending, owner, mapping, saved, staged>>
Versions == 1..4
\* Two older releases with independently populated homes and checkout mappings.
Init == /\ selected \in 1..2
        /\ installed = 1..2 /\ published = installed /\ pending = 0
        /\ owner = [v \in Versions |-> IF v <= 2 THEN v ELSE 0]
        /\ mapping = owner
        /\ saved = 0 /\ staged = 0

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
Manager == /\ staged = 0
           /\ (Commit \/ Crash \/ (\E v \in Versions : Publish(v) \/ Select(v)))
           /\ UNCHANGED <<saved, staged>>

\* Track home 2 (the published reader). Creation is an atomic record
\* publication. Stopping or switching before the first boot is permitted.
channel == <<selected, installed, published, pending, owner, mapping>>
Create == /\ pending = 0 /\ owner[selected] = 2 /\ saved = 0
          /\ saved' = IF SaveCreator THEN selected ELSE 2
          /\ UNCHANGED <<channel, staged>>
Boot == /\ pending = 0 /\ owner[selected] = 2 /\ saved # 0 /\ staged = 0
        /\ staged' = IF selected = 2 THEN saved ELSE selected
        /\ UNCHANGED <<channel, saved>>
Stop == /\ staged # 0 /\ staged' = 0
        /\ UNCHANGED <<channel, saved>>
Next == Manager \/ Create \/ Boot \/ Stop
Spec == Init /\ [][Next]_vars
RetainsMapping == /\ selected \in installed /\ installed \subseteq published
                  /\ owner[selected] = mapping[selected]
BootMatchesReader == staged = 0 \/ staged = selected
============================================================================
