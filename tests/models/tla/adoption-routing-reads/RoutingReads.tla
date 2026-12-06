--------------------------- MODULE RoutingReads ---------------------------
(* The order of reads and effects in a routed adoption (HACK-2986), and the
   rollback of a new route claim when preparation is refused (HACK-2987).

   One Hack process runs one command step by step: `hack up` or `hack down`
   on an adopted routed project, a leased command (`ps`, `logs`, `exec`,
   `open`), `hack config adopt --stop` (preparation, the stop step,
   publication) or `hack config adopt --rollback`. A foreign actor may change
   an engine fact, a local file or the run state of the containers between
   any two steps. The proxy follows the run state with a delay.

   A full read looks at the engine (resources, ingress, container inventory)
   and at the local files (project files, the saved generation, the receipt,
   the route claims). The read nearest an effect is one step with that
   effect: the step is named after the read. A read in NoEngine keeps its
   local part and takes no engine observation. An entry read in NoEngine
   enters a routing proof with the observation the process already holds.

   - engine, local: "ok" until the foreign actor changes them.
   - run: the adopted containers; proxy: the routes the proxy serves.
   - phase, pending, handoff, staged: the receipt. claims: the route claims.
   - layout: the project files (the originals or the published candidate).
   - obs: the engine observation the process holds: "fresh" after an engine
     read and across Hack's private writes, "stale" after Hack's own engine
     or file effect, "none" outside the lock.
   - misuse: the first entry read that entered a proof with an observation
     that was not fresh.
   - bad: effects taken while the engine was changed and unread, or while
     the proxy was not in the state the effect needs.
   - foreignAt: the step before which the foreign actor first acted.

   Negative controls add reads to NoEngine and limit the foreign actor to
   one gap (ForeignAt). A window in NoWindow is not run at all.
   DiscardOnRefusal = FALSE keeps a staged receipt after a refusal.
   HandoffFirst = FALSE releases the route claims before the receipt records
   the handoff. RollbackAtStore = FALSE is the order before HACK-2987: a
   refusal at the store's read of the new generation keeps the new route
   claim. *)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS Commands, NoEngine, NoWindow, ForeignAt, DiscardOnRefusal,
          HandoffFirst, RollbackAtStore

VARIABLES cmd, pc, status, lock, engine, local, run, proxy, phase, pending,
          handoff, claims, layout, staged, obs, misuse, bad, flipped,
          foreignAt

vars == <<cmd, pc, status, lock, engine, local, run, proxy, phase, pending,
          handoff, claims, layout, staged, obs, misuse, bad, flipped,
          foreignAt>>

\* A step: name, kind, effect, the run state and the proxy state it needs.
S(n, k, e, r, p) == [n |-> n, k |-> k, e |-> e, r |-> r, p |-> p]
Lock == S("lock", "lock", "none", "any", "any")
Unlock == S("unlock", "unlock", "none", "any", "any")
Read(n, r) == S(n, "read", "none", r, "any")
Entry(n) == S(n, "entry", "none", "target", "any")
Window(n) == S(n, "window", "none", "target", "target")
Effect(n, e, r, p) == S(n, "effect", e, r, p)
Private(n, e) == S(n, "private", e, "any", "any")

\* The lock-free load before a locked command.
Load == <<Read("L", "any")>>

\* hack up, hack down and the stop step of adopt --stop.
Mutation ==
  <<Lock,
    Effect("R1", "begin", "any", "any"),
    Read("R2", "any"),
    Effect("F", "engine", "any", "any"),
    Private("settle", "settle"),
    Read("R3", "target"),
    Entry("R4"),
    Window("W1"),
    Effect("R5", "complete", "target", "target"),
    Private("stage", "stage"),
    Entry("R6"),
    Window("W2"),
    Effect("R7", "commit", "target", "target"),
    Unlock>>

\* ps, logs, exec, open: a read, the command, a read.
Lease ==
  <<Lock, Effect("G1", "use", "any", "any"), Read("G2", "any"), Unlock>>

Preparation ==
  <<Lock,
    Read("B1", "any"),
    Read("B2", "any"),
    Read("B3", "any"),
    Effect("B4", "generate", "any", "any"),
    Read("B5", "any"),
    Read("B6", "any"),
    Effect("B7", "prepared", "any", "any"),
    Unlock>>

Publication ==
  <<Lock,
    Effect("Q0", "switching", "target", "any"),
    Entry("Q1"),
    Window("Wq1"),
    Effect("Q2", "swap", "target", "target"),
    Entry("Q3"),
    Private("stage", "stage"),
    Window("Wq2"),
    Effect("Q4", "active", "target", "target"),
    Unlock>>

Rollback ==
  <<Lock,
    Effect("K0", "rolling-back", "target", "any"),
    Effect("K1", "restore", "target", "any"),
    Read("K2", "target"),
    Private("stage", "stage"),
    Entry("K3"),
    Window("Wk1"),
    Effect("K4", IF HandoffFirst THEN "releasing" ELSE "release",
           "target", "target"),
    Entry("K4e"),
    Window("Wk2"),
    Effect("K5", IF HandoffFirst THEN "release" ELSE "releasing",
           "target", "target"),
    Private("stage", "stage"),
    Entry("K5e"),
    Window("Wk3"),
    Effect("K6", "rolled-back", "target", "target"),
    Unlock>>

Prog ==
  CASE cmd = "up" -> Load \o Mutation
    [] cmd = "down" -> Load \o Mutation
    [] cmd = "lease" -> Load \o Lease
    [] cmd = "adopt" -> Preparation \o Mutation \o Publication
    [] OTHER -> Rollback

Target == IF cmd = "up" THEN "running" ELSE "stopped"
Routes(r) == IF r = "running" THEN "serving" ELSE "dropped"

\* Hack's own engine and file effects. Everything else Hack writes is a
\* private receipt or claim write.
WorldEffects == {"engine", "swap", "restore", "use"}

Init ==
  /\ cmd \in Commands
  /\ pc = 1
  /\ status = "running"
  /\ lock = "free"
  /\ engine = "ok"
  /\ local = "ok"
  /\ run = IF cmd \in {"up", "rollback"} THEN "stopped" ELSE "running"
  /\ proxy = Routes(run)
  /\ phase = IF cmd = "adopt" THEN "none" ELSE "active"
  /\ pending = "none"
  /\ handoff = "held"
  /\ claims = IF cmd = "adopt" THEN "none" ELSE "held"
  /\ layout = IF cmd = "adopt" THEN "originals" ELSE "candidate"
  /\ staged = FALSE
  /\ obs = "none"
  /\ misuse = "none"
  /\ bad = {}
  /\ flipped = FALSE
  /\ foreignAt = "none"

AtStep == status = "running" /\ pc <= Len(Prog)
Cur == Prog[pc]
Sees(s) == s.n \notin NoEngine
Passes(s) ==
  /\ local = "ok"
  /\ s.r = "target" => run = Target
  /\ Sees(s) => engine = "ok"

Advance ==
  /\ pc' = pc + 1
  /\ status' = IF pc = Len(Prog) THEN "done" ELSE status

\* A refusal leaves the lock and discards a staged receipt. Preparation
\* holds the live attempt of its new route claim until the receipt names the
\* generation, and rolls the claim back at every refusal before that: at the
\* two rechecks after the generation folder and at the store's read.
RollbackSteps ==
  {"B5", "B6"} \cup (IF RollbackAtStore THEN {"B7"} ELSE {})

Refuse ==
  /\ status' = "refused"
  /\ lock' = "free"
  /\ staged' = (staged /\ ~DiscardOnRefusal)
  /\ claims' = IF Cur.n \in RollbackSteps THEN "none" ELSE claims
  /\ UNCHANGED <<cmd, pc, engine, local, run, proxy, phase, pending, handoff,
                 layout, obs, misuse, bad, flipped, foreignAt>>

TakeLock ==
  /\ AtStep
  /\ Cur.k = "lock"
  /\ lock' = "held"
  /\ Advance
  /\ UNCHANGED <<cmd, engine, local, run, proxy, phase, pending, handoff,
                 claims, layout, staged, obs, misuse, bad, flipped, foreignAt>>

\* No observation is carried out of the lock.
LeaveLock ==
  /\ AtStep
  /\ Cur.k = "unlock"
  /\ lock' = "free"
  /\ obs' = "none"
  /\ Advance
  /\ UNCHANGED <<cmd, engine, local, run, proxy, phase, pending, handoff,
                 claims, layout, staged, misuse, bad, flipped, foreignAt>>

\* A read that guards no effect by itself. An entry read without an engine
\* part enters a proof with the held observation.
DoRead ==
  /\ AtStep
  /\ Cur.k \in {"read", "entry"}
  /\ IF Passes(Cur)
       THEN /\ Advance
            /\ obs' = IF Sees(Cur) THEN "fresh" ELSE obs
            /\ misuse' = IF /\ Cur.k = "entry"
                            /\ ~Sees(Cur)
                            /\ obs # "fresh"
                            /\ misuse = "none"
                         THEN Cur.n
                         ELSE misuse
            /\ UNCHANGED <<cmd, lock, engine, local, run, proxy, phase,
                           pending, handoff, claims, layout, staged, bad,
                           flipped, foreignAt>>
       ELSE Refuse

\* The routing window: the run state and the proxy's routes, between engine
\* observations. It passes once the proxy has followed, or refuses. A window
\* in NoEngine keeps its route reads. A window in NoWindow is not run.
DoWindow ==
  /\ AtStep
  /\ Cur.k = "window"
  /\ IF Cur.n \in NoWindow
       THEN /\ Advance
            /\ UNCHANGED <<cmd, lock, engine, local, run, proxy, phase,
                           pending, handoff, claims, layout, staged, obs,
                           misuse, bad, flipped, foreignAt>>
       ELSE \/ /\ Passes(Cur)
               /\ proxy = Routes(Target)
               /\ Advance
               /\ obs' = IF Sees(Cur) THEN "fresh" ELSE obs
               /\ UNCHANGED <<cmd, lock, engine, local, run, proxy, phase,
                              pending, handoff, claims, layout, staged,
                              misuse, bad, flipped, foreignAt>>
            \/ /\ ~(Passes(Cur) /\ proxy = Routes(Target))
               /\ Refuse

Apply(e) ==
  /\ phase' = IF e \in {"prepared", "switching", "active", "rolling-back",
                        "rolled-back"}
                THEN e
                ELSE phase
  /\ pending' = CASE e = "begin" -> "prospective"
                  [] e = "settle" -> "settled"
                  [] e = "commit" -> "none"
                  [] OTHER -> pending
  /\ handoff' = IF e = "releasing" THEN "releasing" ELSE handoff
  /\ claims' = CASE e = "begin" -> "attempt"
                 [] e \in {"complete", "generate"} -> "held"
                 [] e = "release" -> "released"
                 [] OTHER -> claims
  /\ layout' = CASE e = "swap" -> "candidate"
                 [] e = "restore" -> "originals"
                 [] OTHER -> layout
  /\ staged' = CASE e = "stage" -> TRUE
                 [] e \in {"commit", "active", "releasing", "rolled-back"}
                      -> FALSE
                 [] OTHER -> staged
  /\ run' = IF e = "engine" THEN Target ELSE run

\* Hack's private receipt writes: the staged receipt and the settled result.
DoPrivate ==
  /\ AtStep
  /\ Cur.k = "private"
  /\ Apply(Cur.e)
  /\ Advance
  /\ UNCHANGED <<cmd, lock, engine, local, proxy, obs, misuse, bad, flipped,
                 foreignAt>>

\* The read nearest an effect and the effect, as one step.
DoEffect ==
  /\ AtStep
  /\ Cur.k = "effect"
  /\ IF Passes(Cur)
       THEN /\ Apply(Cur.e)
            /\ Advance
            /\ bad' = IF \/ engine = "foreign"
                         \/ Cur.p = "target" /\ proxy # Routes(Target)
                         \/ lock # "held"
                       THEN bad \cup {Cur.e}
                       ELSE bad
            /\ obs' = CASE Cur.e \in WorldEffects -> "stale"
                        [] Sees(Cur) -> "fresh"
                        [] OTHER -> obs
            /\ UNCHANGED <<cmd, lock, engine, local, proxy, misuse, flipped,
                           foreignAt>>
       ELSE Refuse

ForeignMay == AtStep /\ (ForeignAt = {} \/ Cur.n \in ForeignAt)
Mark == foreignAt' = IF foreignAt = "none" THEN Cur.n ELSE foreignAt

\* A resource, the ingress or the container inventory changes and stays so.
ForeignEngine ==
  /\ ForeignMay
  /\ engine = "ok"
  /\ engine' = "foreign"
  /\ Mark
  /\ UNCHANGED <<cmd, pc, status, lock, local, run, proxy, phase, pending,
                 handoff, claims, layout, staged, obs, misuse, bad, flipped>>

\* A project file, a saved generation file, the receipt or a claim changes.
ForeignLocal ==
  /\ ForeignMay
  /\ local = "ok"
  /\ local' = "foreign"
  /\ Mark
  /\ UNCHANGED <<cmd, pc, status, lock, engine, run, proxy, phase, pending,
                 handoff, claims, layout, staged, obs, misuse, bad, flipped>>

\* Someone else starts or stops the adopted containers, once.
ForeignRun ==
  /\ ForeignMay
  /\ ~flipped
  /\ flipped' = TRUE
  /\ run' = IF run = "running" THEN "stopped" ELSE "running"
  /\ Mark
  /\ UNCHANGED <<cmd, pc, status, lock, engine, local, proxy, phase, pending,
                 handoff, claims, layout, staged, obs, misuse, bad>>

\* The proxy follows the run state after a delay.
ProxySync ==
  /\ status = "running"
  /\ proxy # Routes(run)
  /\ proxy' = Routes(run)
  /\ UNCHANGED <<cmd, pc, status, lock, engine, local, run, phase, pending,
                 handoff, claims, layout, staged, obs, misuse, bad, flipped,
                 foreignAt>>

Next == TakeLock \/ LeaveLock \/ DoRead \/ DoWindow \/ DoPrivate \/ DoEffect
          \/ ForeignEngine \/ ForeignLocal \/ ForeignRun \/ ProxySync

Spec == Init /\ [][Next]_vars

EffectNames == {"begin", "engine", "complete", "commit", "use", "generate",
                "prepared", "switching", "swap", "active", "rolling-back",
                "restore", "releasing", "release", "rolled-back"}

StepNames == {"none", "lock", "unlock", "settle", "stage", "L", "R1", "R2",
              "F", "R3", "R4", "W1", "R5", "R6", "W2", "R7", "G1", "G2",
              "B1", "B2", "B3", "B4", "B5", "B6", "B7", "Q0", "Q1", "Wq1",
              "Q2", "Q3", "Wq2", "Q4", "K0", "K1", "K2", "K3", "Wk1", "K4",
              "K4e", "Wk2", "K5", "K5e", "Wk3", "K6"}

TypeOK ==
  /\ cmd \in {"up", "down", "lease", "adopt", "rollback"}
  /\ pc \in 1..(Len(Prog) + 1)
  /\ status \in {"running", "refused", "done"}
  /\ lock \in {"free", "held"}
  /\ engine \in {"ok", "foreign"}
  /\ local \in {"ok", "foreign"}
  /\ run \in {"running", "stopped"}
  /\ proxy \in {"serving", "dropped"}
  /\ phase \in {"none", "prepared", "switching", "active", "rolling-back",
                "rolled-back"}
  /\ pending \in {"none", "prospective", "settled"}
  /\ handoff \in {"held", "releasing"}
  /\ claims \in {"none", "held", "attempt", "released"}
  /\ layout \in {"originals", "candidate"}
  /\ staged \in BOOLEAN
  /\ obs \in {"none", "fresh", "stale"}
  /\ misuse \in StepNames
  /\ bad \subseteq EffectNames
  /\ flipped \in BOOLEAN
  /\ foreignAt \in StepNames

\* No effect is taken on an engine change no read saw, on routes the proxy
\* has not followed, or outside the lock.
NoUnprovenEffect == bad = {}

\* A proof enters only with an observation taken after Hack's last engine or
\* file effect, under the same lock.
ReuseRule == misuse = "none"

\* A refused save leaves nothing staged, and nothing is staged outside the
\* lock.
NothingStagedAfterRefusal ==
  /\ status = "refused" => ~staged
  /\ staged => lock = "held"

\* The order of the handoff and of the publication.
HandoffOrder ==
  /\ claims = "released" => handoff = "releasing"
  /\ handoff = "releasing" =>
       /\ layout = "originals"
       /\ phase \in {"rolling-back", "rolled-back"}
  /\ phase = "rolled-back" => claims = "released"
  /\ phase = "active" => layout = "candidate"
  /\ phase = "switching" => claims = "held"
  /\ claims = "attempt" => pending # "none"
  /\ pending = "prospective" => claims = "attempt"

\* A refused preparation leaves no route claim that no receipt names. Before
\* HACK-2987 it did not hold for a change made after the last recheck and
\* before the store's read (control `stranded-before`).
NoStrandedClaim == status = "refused" => ~(claims = "held" /\ phase = "none")

\* The read and effect order alone: what the order before HACK-2987 holds.
ReadsSafe ==
  /\ TypeOK
  /\ NoUnprovenEffect
  /\ ReuseRule
  /\ NothingStagedAfterRefusal
  /\ HandoffOrder

Safe ==
  /\ ReadsSafe
  /\ NoStrandedClaim

\* Reachability: the command in Commands does finish.
NeverDone == status # "done"
=============================================================================
