(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith.

(* The fence belongs to the Pool owner, not to an individual volume or its
   dirty map. This model does not decide which root persisted on error. *)
Inductive owner := Live | RequiresReopen.
Inductive barrier_result := Confirmed | Uncertain.
Inductive request := BufferedEdit | Flush (dirty : bool).
Inductive path := Edit | LowerSync | Publish | Refuse.

Definition finish_publication s result :=
  match s, result with
  | Live, Confirmed => Live
  | _, _ => RequiresReopen
  end.

Definition admit s r :=
  match s with
  | RequiresReopen => Refuse
  | Live =>
      match r with
      | BufferedEdit => Edit
      | Flush false => LowerSync
      | Flush true => Publish
      end
  end.

Theorem uncertain_publication_refuses_every_volume_request r :
  admit (finish_publication Live Uncertain) r = Refuse.
Proof. reflexivity. Qed.

Theorem receipts_cannot_clear_a_live_owner_fence results :
  fold_left finish_publication results RequiresReopen = RequiresReopen.
Proof. induction results as [|result rest IH]; simpl; auto. Qed.

Theorem healthy_clean_flush_still_reaches_lower_sync :
  admit Live (Flush false) = LowerSync.
Proof. reflexivity. Qed.

(* Refinement: Pool::mutation_requires_reopen reflects the lower gate
   after failed marker verification. PoolRuntime combines it with its own
   publication latch before either buffered admission or barrier dispatch.
   Reopen and explicit device lifecycle recovery are outside this model. *)
Definition effective_owner (runtime_fence pool_fence : bool) :=
  if orb runtime_fence pool_fence then RequiresReopen else Live.

Theorem pool_fence_refuses_every_volume_request runtime_fence r :
  admit (effective_owner runtime_fence true) r = Refuse.
Proof. destruct runtime_fence; reflexivity. Qed.

Theorem healthy_gates_preserve_clean_barrier :
  admit (effective_owner false false) (Flush false) = LowerSync.
Proof. reflexivity. Qed.

(* The owner holds the Pool while it extends a reservation. The lower
   publisher returns to Converged only after its successful verification;
   failure returns with ReservationPending. Either gate's failure must
   refuse ordinary edits and flushes before a second carrier can stage. *)
Inductive reservation_state := Converged | ReservationPending.
Definition finish_reservation result :=
  match result with Confirmed => Converged | Uncertain => ReservationPending end.
Definition reservation_fence state :=
  match state with Converged => false | ReservationPending => true end.

Theorem failed_reservation_refuses_every_volume_request runtime_fence r :
  admit (effective_owner runtime_fence
    (reservation_fence (finish_reservation Uncertain))) r = Refuse.
Proof. apply pool_fence_refuses_every_volume_request. Qed.

Theorem confirmed_reservation_preserves_clean_barrier :
  admit (effective_owner false
    (reservation_fence (finish_reservation Confirmed))) (Flush false) = LowerSync.
Proof. reflexivity. Qed.

Print Assumptions failed_reservation_refuses_every_volume_request.
Print Assumptions confirmed_reservation_preserves_clean_barrier.
Print Assumptions pool_fence_refuses_every_volume_request.
Print Assumptions healthy_gates_preserve_clean_barrier.
Print Assumptions uncertain_publication_refuses_every_volume_request.
Print Assumptions receipts_cannot_clear_a_live_owner_fence.
Print Assumptions healthy_clean_flush_still_reaches_lower_sync.

(* Live status observes both latches under the same owner. The access
   projection describes Pool mutation admission, not member health,
   per-dataset permissions, or the persistence result of a failed commit. *)
Inductive reported_access := ReadOnly | ReadWrite | ReopenRequired.
Definition status_access (read_only runtime_fence pool_fence : bool) :=
  match effective_owner runtime_fence pool_fence with
  | RequiresReopen => ReopenRequired
  | Live => if read_only then ReadOnly else ReadWrite
  end.

Theorem reported_reopen_denies_volume_mutation ro runtime_fence pool_fence r :
  status_access ro runtime_fence pool_fence = ReopenRequired ->
  admit (effective_owner runtime_fence pool_fence) r = Refuse.
Proof.
  unfold status_access. destruct (effective_owner runtime_fence pool_fence);
    [destruct ro; discriminate | reflexivity].
Qed.

Theorem either_latch_reports_reopen ro runtime_fence pool_fence :
  runtime_fence = true \/ pool_fence = true ->
  status_access ro runtime_fence pool_fence = ReopenRequired.
Proof.
  intros [-> | ->]; [reflexivity | destruct runtime_fence; reflexivity].
Qed.

Theorem unfenced_preserves_import_access (ro : bool) :
  status_access ro false false = if ro then ReadOnly else ReadWrite.
Proof. reflexivity. Qed.

Print Assumptions reported_reopen_denies_volume_mutation.
Print Assumptions either_latch_reports_reopen.
Print Assumptions unfenced_preserves_import_access.

(* FUSE also has filesystem-local and filesystem intent-log latches.
   Standalone ublk has neither. An unrelated lease or repair restriction is
   not a local publication latch. *)
Definition mounted_status_access read_only fs_fence intent_fence runtime_fence pool_fence :=
  status_access read_only (orb (orb fs_fence intent_fence) runtime_fence) pool_fence.

Theorem mounted_latches_report_reopen ro fs_fence intent_fence runtime_fence pool_fence :
  fs_fence = true \/ intent_fence = true ->
  mounted_status_access ro fs_fence intent_fence runtime_fence pool_fence = ReopenRequired.
Proof. intros [-> | ->]; [reflexivity | destruct fs_fence; reflexivity]. Qed.

Theorem mounted_without_local_latches_uses_pool_rule ro runtime_fence pool_fence :
  mounted_status_access ro false false runtime_fence pool_fence =
  status_access ro runtime_fence pool_fence.
Proof. reflexivity. Qed.

Print Assumptions mounted_latches_report_reopen.
Print Assumptions mounted_without_local_latches_uses_pool_rule.

(* The raw Store and Pool share a gate. Receipt authority can be renewed
   while the owner is live; a failed span or inventory publication cannot.
   Finish is called after the Store's attempt under the same mutable owner.
   Preflight refusal does not start publication. The selected bytes and
   their survival across a cut are outside this model. *)
Record raw_mutation_gate := {
  receipt_authority : bool;
  raw_transition_fence : bool;
}.

Inductive raw_transition_result := NotStarted | Verified | FailedAfterStart.

Definition update_receipt_authority gate allowed :=
  {| receipt_authority := allowed;
     raw_transition_fence := raw_transition_fence gate |}.

Definition finish_raw_transition gate result :=
  match result with
  | FailedAfterStart =>
      {| receipt_authority := receipt_authority gate; raw_transition_fence := true |}
  | NotStarted | Verified => gate
  end.

Definition allows_raw_mutation gate :=
  andb (receipt_authority gate) (negb (raw_transition_fence gate)).

Theorem failed_raw_transition_refuses_every_volume_request gate runtime_fence r :
  admit (effective_owner runtime_fence
    (raw_transition_fence (finish_raw_transition gate FailedAfterStart))) r = Refuse.
Proof. apply pool_fence_refuses_every_volume_request. Qed.

Theorem refreshing_receipt_authority_cannot_unfence_raw_mutation gate allowed :
  allows_raw_mutation
    (update_receipt_authority (finish_raw_transition gate FailedAfterStart) allowed) = false.
Proof. now destruct allowed. Qed.

Theorem failed_raw_transition_reports_reopen gate allowed ro runtime_fence :
  status_access ro runtime_fence (raw_transition_fence
    (update_receipt_authority (finish_raw_transition gate FailedAfterStart) allowed)) = ReopenRequired.
Proof. now destruct runtime_fence. Qed.

Theorem no_failed_publication_preserves_gate gate result :
  result <> FailedAfterStart -> finish_raw_transition gate result = gate.
Proof. now destruct result. Qed.

Print Assumptions failed_raw_transition_refuses_every_volume_request.
Print Assumptions refreshing_receipt_authority_cannot_unfence_raw_mutation.
Print Assumptions failed_raw_transition_reports_reopen.
Print Assumptions no_failed_publication_preserves_gate.

(* A mounted carrier can fail the final Pool barrier after its commit
   returned success, or after discovering it has no dirty work. The
   barrier result comes from the Pool; this does not establish which
   bytes persisted. Keep the error and latch the shared runtime before
   releasing the owner. Commit and admission refusals that do not reach
   the barrier do not invent a new fence. *)
Inductive mounted_drain_result (error : Type) :=
  | RefusedBeforeBarrier (e : error)
  | BarrierConfirmed
  | BarrierFailed (e : error).

Definition finish_mounted_drain {error} (latched : bool)
    (result : mounted_drain_result error) : bool * option error :=
  match result with
  | RefusedBeforeBarrier _ e => (latched, Some e)
  | BarrierConfirmed _ => (latched, None)
  | BarrierFailed _ e => (true, Some e)
  end.

Theorem failed_mount_barrier_keeps_error_and_refuses_sibling {error}
    latched pool_fence (e : error) r :
  let (next, original) := finish_mounted_drain latched (BarrierFailed _ e) in
  original = Some e /\ admit (effective_owner next pool_fence) r = Refuse.
Proof. simpl; auto. Qed.

Theorem mount_drain_before_barrier_preserves_existing_latch {error} latched (e : error) :
  finish_mounted_drain latched (RefusedBeforeBarrier _ e) = (latched, Some e).
Proof. reflexivity. Qed.

Theorem confirmed_mount_barrier_preserves_live_sibling_requests r :
  let (next, reply) := finish_mounted_drain false (BarrierConfirmed unit) in
  reply = None /\ admit (effective_owner next false) r = admit Live r.
Proof. simpl; auto. Qed.

Theorem mount_drain_never_clears_a_latch {error} (r : mounted_drain_result error) :
  fst (finish_mounted_drain true r) = true.
Proof. destruct r; reflexivity. Qed.

Print Assumptions failed_mount_barrier_keeps_error_and_refuses_sibling.
Print Assumptions confirmed_mount_barrier_preserves_live_sibling_requests.

(* One exclusive dirty export. A queue turn can publish, not acknowledge
   a future FLUSH. The owner rechecks authority at publication. The actual
   ledger, poll scheduling and fit of the next inventory are not modeled. *)
Module IdleWriteback.
Section Export.
Variable error : Type.
Record image := {
  gate : owner;
  dirty : bool;
  pending : option error
}.

Definition poll (eligible : bool) (s : image) (outcome : mounted_drain_result error) :=
  match eligible, gate s, dirty s, pending s with
  | true, Live, true, None =>
      match outcome with
      | BarrierConfirmed _ => {| gate := Live; dirty := false; pending := None |}
      | RefusedBeforeBarrier _ e => {| gate := Live; dirty := true; pending := Some e |}
      | BarrierFailed _ e => {| gate := RequiresReopen; dirty := true; pending := Some e |}
      end
  | _, _, _, _ => s
  end.

Definition barrier s :=
  match pending s with
  | Some e => inl e
  | None => inr (admit (gate s) (Flush (dirty s)))
  end.

(* One observed generation per export. Observation is not authorization.
   A busy queue gets one check per new observation, not per request. A
   quiet queue can retry when a transient obstacle clears on the same root.
   Neither scheduling nor visibility within any deadline is assumed. *)
Definition turn (empty due : bool) (observed seen : nat) s result :=
  if dirty s then
    (observed, poll ((empty || negb (Nat.eqb observed seen)) && due) s result)
  else (seen, s).

Theorem busy_observation_once observed seen s result next :
  dirty s = true -> observed <> seen ->
  turn false true observed seen s result = (observed, poll true s result) /\
  turn false true observed observed s next = (observed, s).
Proof.
  intros D N. apply Nat.eqb_neq in N. unfold turn.
  now rewrite D, N, Nat.eqb_refl.
Qed.

Theorem stale_notice_cannot_publish empty observed seen s result :
  snd (turn empty false observed seen s result) = s.
Proof.
  unfold turn. destruct (dirty s); [rewrite Bool.andb_false_r|]; reflexivity.
Qed.

Theorem empty_turn_can_retry observed s result :
  dirty s = true -> turn true true observed observed s result = (observed, poll true s result).
Proof. intro D. unfold turn. now rewrite D. Qed.

Theorem only_confirmation_clears_dirty eligible s result :
  dirty s = true -> dirty (poll eligible s result) = false ->
  eligible = true /\ result = BarrierConfirmed error /\
  barrier (poll eligible s result) = inr LowerSync.
Proof.
  destruct s as [g d p]; simpl. intros ->.
  destruct eligible, g, p, result; simpl; intuition discriminate.
Qed.

Theorem error_survives_polls s (e : error) turns :
  pending s = Some e ->
  fold_left (fun state r => poll true state r) turns s = s /\ barrier s = inl e.
Proof.
  destruct s as [g d p]; simpl. intros ->. split; [|reflexivity].
  induction turns as [|r rest IH]; [reflexivity|].
  now destruct g, d.
Qed.

Theorem failed_poll_keeps_claim_and_error e :
  let s := {|gate := Live; dirty := true; pending := None|} in
  let refused := poll true s (RefusedBeforeBarrier _ e) in
  let lost := poll true s (BarrierFailed _ e) in
  dirty refused = true /\ barrier refused = inl e /\ gate refused = Live /\
  dirty lost = true /\ barrier lost = inl e /\ gate lost = RequiresReopen.
Proof. repeat split. Qed.
End Export.
End IdleWriteback.

Print Assumptions IdleWriteback.only_confirmation_clears_dirty.
Print Assumptions IdleWriteback.error_survives_polls.
Print Assumptions IdleWriteback.failed_poll_keeps_claim_and_error.
Print Assumptions IdleWriteback.busy_observation_once.
Print Assumptions IdleWriteback.stale_notice_cannot_publish.
Print Assumptions IdleWriteback.empty_turn_can_retry.
