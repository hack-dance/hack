------------------------- MODULE ArchiveInstances -------------------------
\* HACK-2813: two routed instances (a main and a `--branch`) hold one lease
\* each in one shared HTTPS owner. The provider VM dies, so the owner is dead
\* and bound to an earlier pool boot. Each instance's `up -d` or `down` then
\* recovers its own graph and must get its lease out of that dead owner.
\*
\* Source mapping (`shared_https_recovery.rs`, `native-https-owner.ts`):
\*   RecoverRun(i)  the instance's dead-owner graph cleanup (`stopped-data-
\*                  retained`), which `HttpsArchiveGuard` proves for its run
\*   Archive(i)     `archive`: the first instance moves the dead owner with
\*                  every lease pinned (`other_leases`); with MultiLease = FALSE
\*                  (the code before) it accepted exactly one lease
\*   Member(i)      `archive_member`: an instance whose lease was pinned in a
\*                  completed archive proves its own run and records its own
\*                  release; MemberRelease = FALSE is the code before (it asked
\*                  for an archive of an owner that was already moved)
\*   StartOwner     a new shared owner starts once the dead one is archived
\*   Up(i)          the instance starts again on the new owner
\* ScopedClaims = FALSE is the guard before: an archive required every run of
\* the pool owner, siblings included, to have retired its publications, so the
\* first instance's `up -d` refused until the other one had recovered.
\* CheckProof = FALSE releases a member without proving its run.
EXTENDS TLC, FiniteSets
CONSTANTS MultiLease, MemberRelease, CheckProof, ScopedClaims
Instances == {"main", "branch"}
VARIABLES owner, leases, pinned, recovered, released, newOwner, up
vars == <<owner, leases, pinned, recovered, released, newOwner, up>>

Init == /\ owner = "dead" /\ leases = Instances /\ pinned = {}
        /\ recovered = {} /\ released = {} /\ newOwner = FALSE /\ up = {}

RecoverRun(i) == /\ i \notin recovered /\ recovered' = recovered \cup {i}
                 /\ UNCHANGED <<owner, leases, pinned, released, newOwner, up>>
Archive(i) == /\ owner = "dead" /\ i \in recovered /\ i \in leases
              /\ ~newOwner /\ (MultiLease \/ leases = {i})
              /\ (ScopedClaims \/ recovered = Instances)
              /\ owner' = "archived" /\ pinned' = leases \ {i} /\ leases' = {}
              /\ released' = released \cup {i}
              /\ UNCHANGED <<recovered, newOwner, up>>
Member(i) == /\ MemberRelease /\ owner = "archived" /\ i \in pinned
             /\ i \notin released /\ (i \in recovered \/ ~CheckProof)
             /\ released' = released \cup {i}
             /\ UNCHANGED <<owner, leases, pinned, recovered, newOwner, up>>
StartOwner == /\ owner = "archived" /\ ~newOwner /\ newOwner' = TRUE
              /\ UNCHANGED <<owner, leases, pinned, recovered, released, up>>
Up(i) == /\ i \in released /\ i \in recovered /\ newOwner /\ i \notin up
         /\ up' = up \cup {i}
         /\ UNCHANGED <<owner, leases, pinned, recovered, released, newOwner>>

Next == \E i \in Instances :
            RecoverRun(i) \/ Archive(i) \/ Member(i) \/ Up(i)
        \/ StartOwner
Spec == Init /\ [][Next]_vars
FairSpec == /\ Spec
            /\ \A i \in Instances : /\ WF_vars(RecoverRun(i))
                                    /\ WF_vars(Archive(i))
                                    /\ WF_vars(Member(i)) /\ WF_vars(Up(i))
            /\ WF_vars(StartOwner)

TypeOK == /\ owner \in {"dead", "archived"}
          /\ leases \subseteq Instances /\ pinned \subseteq Instances
          /\ recovered \subseteq Instances /\ released \subseteq Instances
          /\ newOwner \in BOOLEAN /\ up \subseteq Instances
AllUp == up = Instances
\* No reachable state is stuck: something can still happen, or both are up.
NoDeadEnd == AllUp \/ ENABLED Next
\* Each instance gets out by its own commands alone: until it is up, one of its
\* own steps (or the new owner's start) is enabled, whatever the other does.
OwnStep(i) == RecoverRun(i) \/ Archive(i) \/ Member(i) \/ Up(i) \/ StartOwner
EachProceeds == \A i \in Instances : i \in up \/ ENABLED OwnStep(i)
\* A lease is released only for an instance whose own run was proven.
NoUnprovedRelease == released \subseteq recovered
\* Until its release, each lease is in the dead owner or pinned in its archive.
LeaseKept == \A i \in Instances \ released : i \in leases \cup pinned
\* A new owner publishes only after the dead one was archived.
NoPublicationOverDead == newOwner => owner = "archived"
Recovers == <>AllUp
=============================================================================
