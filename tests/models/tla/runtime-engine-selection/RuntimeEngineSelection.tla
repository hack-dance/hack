---- MODULE RuntimeEngineSelection ----
\* Models Hack v5 default engine resolution on Apple Silicon macOS,
\* running-Compose protection across up/down/restart/status, existing-native
\* state protection, and pre-start-only Compose fallback on unsupported native
\* projects.

CONSTANTS
  AllowExplicitFallback,
  AllowPartialStartFallback,
  AllowExistingNativeFallback,
  SkipRunningComposeGuard,
  DefaultNativeOffArm64,
  DefaultNativeWithoutBundle,
  FallbackWithoutDocker

VARIABLES
  cmd,
  isArm64Mac,
  bundledRuntime,
  explicitPin,
  composeRunning,
  nativeStatePresent,
  dockerReachable,
  projectSupported,
  phase,
  engine,
  source,
  reason,
  notice,
  dispatchedNative,
  nativeStarted,
  fellBack

vars == <<
  cmd,
  isArm64Mac,
  bundledRuntime,
  explicitPin,
  composeRunning,
  nativeStatePresent,
  dockerReachable,
  projectSupported,
  phase,
  engine,
  source,
  reason,
  notice,
  dispatchedNative,
  nativeStarted,
  fellBack
>>

Commands == {"up", "down", "restart", "status"}
MutatingCommands == {"up", "down", "restart"}
Pins == {"none", "explicit_native", "explicit_compose"}
Phases == {
  "init",
  "selected",
  "prestart_refused",
  "partial_failed",
  "done_native",
  "done_compose",
  "refused"
}
Engines == {"none", "native", "compose"}
Sources == {
  "none",
  "explicit",
  "default_native",
  "default_compose"
}
Reasons == {
  "none",
  "explicit_pin",
  "apple_silicon_default",
  "non_apple_silicon",
  "native_runtime_missing",
  "compose_project_running",
  "native_unsupported_fallback"
}
Notices == {"none", "compose_running", "fallback_compose"}

Init ==
  /\ cmd \in Commands
  /\ isArm64Mac \in BOOLEAN
  /\ bundledRuntime \in BOOLEAN
  /\ explicitPin \in Pins
  /\ dockerReachable \in BOOLEAN
  /\ composeRunning \in BOOLEAN
  \* Ideal observation of the target Docker daemon; failed probes, timeouts,
  \* and wrong-daemon observations (e.g. shell daemon vs project-selected
  \* Docker transport) are outside this abstract model and enforced by
  \* `createProjectDockerExec` + `resolveComposeCommandTarget` and CLI tests.
  /\ composeRunning => dockerReachable
  /\ nativeStatePresent \in BOOLEAN
  /\ projectSupported \in BOOLEAN
  /\ phase = "init"
  /\ engine = "none"
  /\ source = "none"
  /\ reason = "none"
  /\ notice = "none"
  /\ dispatchedNative = FALSE
  /\ nativeStarted = FALSE
  /\ fellBack = FALSE

DefaultSelectsNative ==
  /\ (isArm64Mac \/ DefaultNativeOffArm64)
  /\ (bundledRuntime \/ DefaultNativeWithoutBundle)

ResolveEngine ==
  /\ phase = "init"
  /\ phase' = "selected"
  /\ IF explicitPin = "explicit_native" THEN
       /\ engine' = "native"
       /\ source' = "explicit"
       /\ reason' = "explicit_pin"
     ELSE IF explicitPin = "explicit_compose" THEN
       /\ engine' = "compose"
       /\ source' = "explicit"
       /\ reason' = "explicit_pin"
     ELSE IF DefaultSelectsNative THEN
       /\ engine' = "native"
       /\ source' = "default_native"
       /\ reason' = "apple_silicon_default"
     ELSE
       /\ engine' = "compose"
       /\ source' = "default_compose"
       /\ reason' = IF ~isArm64Mac THEN "non_apple_silicon" ELSE "native_runtime_missing"
  /\ UNCHANGED <<
       cmd,
       isArm64Mac,
       bundledRuntime,
       explicitPin,
       composeRunning,
       nativeStatePresent,
       dockerReachable,
       projectSupported,
       notice,
       dispatchedNative,
       nativeStarted,
       fellBack
     >>

ProtectRunningCompose ==
  /\ phase = "selected"
  /\ source = "default_native"
  /\ composeRunning
  /\ ~SkipRunningComposeGuard
  /\ engine' = "compose"
  /\ source' = "default_compose"
  /\ reason' = "compose_project_running"
  /\ notice' = IF cmd \in MutatingCommands THEN "compose_running" ELSE "none"
  /\ phase' = "done_compose"
  /\ UNCHANGED <<
       cmd,
       isArm64Mac,
       bundledRuntime,
       explicitPin,
       composeRunning,
       nativeStatePresent,
       dockerReachable,
       projectSupported,
       dispatchedNative,
       nativeStarted,
       fellBack
     >>

DispatchCompose ==
  /\ phase = "selected"
  /\ engine = "compose"
  /\ phase' = "done_compose"
  /\ UNCHANGED <<
       cmd,
       isArm64Mac,
       bundledRuntime,
       explicitPin,
       composeRunning,
       nativeStatePresent,
       dockerReachable,
       projectSupported,
       engine,
       source,
       reason,
       notice,
       dispatchedNative,
       nativeStarted,
       fellBack
     >>

CanDispatchNative ==
  /\ phase = "selected"
  /\ engine = "native"
  /\ (source # "default_native" \/ ~composeRunning \/ SkipRunningComposeGuard)

DispatchNativeNonUp ==
  /\ CanDispatchNative
  /\ cmd \in {"down", "restart", "status"}
  /\ dispatchedNative' = TRUE
  /\ phase' = "done_native"
  /\ UNCHANGED <<
       cmd,
       isArm64Mac,
       bundledRuntime,
       explicitPin,
       composeRunning,
       nativeStatePresent,
       dockerReachable,
       projectSupported,
       engine,
       source,
       reason,
       notice,
       nativeStarted,
       fellBack
     >>

PrestartNativeRefusal ==
  /\ CanDispatchNative
  /\ cmd = "up"
  /\ ~projectSupported
  /\ dispatchedNative' = TRUE
  /\ phase' = "prestart_refused"
  /\ UNCHANGED <<
       cmd,
       isArm64Mac,
       bundledRuntime,
       explicitPin,
       composeRunning,
       nativeStatePresent,
       dockerReachable,
       projectSupported,
       engine,
       source,
       reason,
       notice,
       nativeStarted,
       fellBack
     >>

StartNativeSuccess ==
  /\ CanDispatchNative
  /\ cmd = "up"
  /\ projectSupported
  /\ dispatchedNative' = TRUE
  /\ nativeStarted' = TRUE
  /\ phase' = "done_native"
  /\ UNCHANGED <<
       cmd,
       isArm64Mac,
       bundledRuntime,
       explicitPin,
       composeRunning,
       nativeStatePresent,
       dockerReachable,
       projectSupported,
       engine,
       source,
       reason,
       notice,
       fellBack
     >>

StartNativePartialFail ==
  /\ CanDispatchNative
  /\ cmd = "up"
  /\ projectSupported
  /\ dispatchedNative' = TRUE
  /\ nativeStarted' = TRUE
  /\ phase' = "partial_failed"
  /\ UNCHANGED <<
       cmd,
       isArm64Mac,
       bundledRuntime,
       explicitPin,
       composeRunning,
       nativeStatePresent,
       dockerReachable,
       projectSupported,
       engine,
       source,
       reason,
       notice,
       fellBack
     >>

FallbackEligible ==
  /\ (source = "default_native" \/ AllowExplicitFallback)
  /\ (dockerReachable \/ FallbackWithoutDocker)
  /\ (~nativeStatePresent \/ AllowExistingNativeFallback)

FallbackToCompose ==
  /\ phase = "prestart_refused"
  /\ FallbackEligible
  /\ engine' = "compose"
  /\ source' = "default_compose"
  /\ reason' = "native_unsupported_fallback"
  /\ notice' = "fallback_compose"
  /\ fellBack' = TRUE
  /\ phase' = "done_compose"
  /\ UNCHANGED <<
       cmd,
       isArm64Mac,
       bundledRuntime,
       explicitPin,
       composeRunning,
       nativeStatePresent,
       dockerReachable,
       projectSupported,
       dispatchedNative,
       nativeStarted
     >>

RefusePrestart ==
  /\ phase = "prestart_refused"
  /\ ~FallbackEligible
  /\ phase' = "refused"
  /\ UNCHANGED <<
       cmd,
       isArm64Mac,
       bundledRuntime,
       explicitPin,
       composeRunning,
       nativeStatePresent,
       dockerReachable,
       projectSupported,
       engine,
       source,
       reason,
       notice,
       dispatchedNative,
       nativeStarted,
       fellBack
     >>

FallbackAfterPartialStart ==
  /\ phase = "partial_failed"
  /\ AllowPartialStartFallback
  /\ FallbackEligible
  /\ engine' = "compose"
  /\ source' = "default_compose"
  /\ reason' = "native_unsupported_fallback"
  /\ notice' = "fallback_compose"
  /\ fellBack' = TRUE
  /\ phase' = "done_compose"
  /\ UNCHANGED <<
       cmd,
       isArm64Mac,
       bundledRuntime,
       explicitPin,
       composeRunning,
       nativeStatePresent,
       dockerReachable,
       projectSupported,
       dispatchedNative,
       nativeStarted
     >>

RefusePartialStart ==
  /\ phase = "partial_failed"
  /\ ~(AllowPartialStartFallback /\ FallbackEligible)
  /\ phase' = "refused"
  /\ UNCHANGED <<
       cmd,
       isArm64Mac,
       bundledRuntime,
       explicitPin,
       composeRunning,
       nativeStatePresent,
       dockerReachable,
       projectSupported,
       engine,
       source,
       reason,
       notice,
       dispatchedNative,
       nativeStarted,
       fellBack
     >>

Next ==
  \/ ResolveEngine
  \/ ProtectRunningCompose
  \/ DispatchCompose
  \/ DispatchNativeNonUp
  \/ PrestartNativeRefusal
  \/ StartNativeSuccess
  \/ StartNativePartialFail
  \/ FallbackToCompose
  \/ RefusePrestart
  \/ FallbackAfterPartialStart
  \/ RefusePartialStart

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ cmd \in Commands
  /\ isArm64Mac \in BOOLEAN
  /\ bundledRuntime \in BOOLEAN
  /\ explicitPin \in Pins
  /\ composeRunning \in BOOLEAN
  /\ nativeStatePresent \in BOOLEAN
  /\ dockerReachable \in BOOLEAN
  /\ projectSupported \in BOOLEAN
  /\ phase \in Phases
  /\ engine \in Engines
  /\ source \in Sources
  /\ reason \in Reasons
  /\ notice \in Notices
  /\ dispatchedNative \in BOOLEAN
  /\ nativeStarted \in BOOLEAN
  /\ fellBack \in BOOLEAN

DefaultNativeRequiresEligibility ==
  source = "default_native" => (explicitPin = "none" /\ isArm64Mac /\ bundledRuntime)

ExplicitPinNeverOverridden ==
  /\ (explicitPin = "explicit_native" => (phase = "init" \/ (engine = "native" /\ ~fellBack)))
  /\ (explicitPin = "explicit_compose" => (phase = "init" \/ engine = "compose"))

NoMidFlightComposeSwitch ==
  (explicitPin = "none" /\ composeRunning) => ~dispatchedNative

NoFallbackAfterPartialStart ==
  fellBack => ~nativeStarted

NoFallbackWithExistingNativeState ==
  fellBack => ~nativeStatePresent

FallbackRequiresReachableDocker ==
  fellBack => dockerReachable

FallbackOnlyForDefaultNativeUp ==
  fellBack => (explicitPin = "none" /\ cmd = "up" /\ ~projectSupported /\ notice = "fallback_compose")

RunningComposeNoticeMatchesCommand ==
  reason = "compose_project_running" =>
    ((cmd \in MutatingCommands /\ notice = "compose_running") \/ (cmd = "status" /\ notice = "none"))

====
