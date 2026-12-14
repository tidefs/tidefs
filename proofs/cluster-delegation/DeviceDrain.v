(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import Holder QueueRecall.
Import ListNotations.
(* One installed writer, block device tag space and attachment-lifetime pin.
   ExactReply is an authenticated durable write decision for a request digest;
   CleanClose represents evidence from the carrier, not a local FD close. *)
Record queue := Queue { pending:nat; applied:nat; closed:bool; detached:bool }.
Inductive event := Submit (key:nat) | ExactReply (key slot:nat) | Ambiguous | Recall | CleanClose.
Definition step q e := if detached q then q else match e with
 | Submit k => if (pending q =? 0) && negb (closed q) then Queue k (applied q) false false else q
 | ExactReply k i => if negb (k =? 0) && (pending q =? k) && (applied q <? i) then
     Queue 0 i (closed q) false else q
 | Ambiguous => q | Recall => Queue (pending q) (applied q) true false
 | CleanClose => if pending q =? 0 then Queue 0 (applied q) true true else q end.
Definition flush q := if (pending q =? 0) && negb (closed q) && negb (detached q) then Some (applied q) else None.
Theorem unknown_blocks_flush q : pending q<>0 -> flush q=None.
Proof. unfold flush. destruct (Nat.eqb_spec (pending q) 0); simpl; congruence. Qed.
Theorem ack_not_teardown q k i : detached (step q (ExactReply k i))=detached q.
Proof. unfold step. destruct (detached q) eqn:D; [exact D|].
 destruct (negb (k =? 0) && (pending q =? k) && (applied q <? i)); simpl; auto. Qed.
Theorem detach_requires_clean_close q e : detached q=false -> detached (step q e)=true -> e=CleanClose /\ pending q=0.
Proof. intros D. unfold step; rewrite D. destruct e; simpl; try rewrite D; try discriminate.
 - destruct ((pending q =? 0) && negb (closed q)); simpl; congruence.
 - destruct (negb (key =? 0) && (pending q =? key) && (applied q <? slot)); simpl; congruence.
 - destruct (Nat.eqb_spec (pending q) 0); simpl; intuition congruence. Qed.
Theorem unknown_preserves_operand q : step q Ambiguous=q.
Proof. unfold step. destruct (detached q); reflexivity. Qed.

(* A repeated route can submit only the pending operand. Expiration, a
   closed gate, and an empty queue cannot initiate a new mutation. *)
Definition resend q (within_budget:bool) :=
 if within_budget && negb (closed q) && negb (detached q) && negb (pending q =? 0)
 then Some (pending q) else None.

Theorem resend_exact_pending q budget k : resend q budget = Some k ->
 budget=true /\ closed q=false /\ detached q=false /\ pending q=k /\ k<>0.
Proof.
 unfold resend. destruct (budget && negb (closed q) && negb (detached q) && negb (pending q =? 0)) eqn:B;
 [|discriminate]. intros [= <-].
 repeat rewrite andb_true_iff in B. destruct B as [[[T C] D] N].
 apply negb_true_iff in C, D, N. apply Nat.eqb_neq in N. tauto.
Qed.

Theorem recall_blocks_resend q budget : resend (step q Recall) budget = None.
Proof. unfold resend,step. destruct (detached q) eqn:D; cbn;
 [rewrite D; destruct budget, (closed q); reflexivity|now destruct budget]. Qed.
(* No ordinary queue event discharges the attachment's Holder use. *)
Definition advance_gate h q e g pin :=
 if detached (step q e) && negb (detached q) then end_use (recall h g) g pin
 else match e with Recall => recall h g | _ => h end.
Theorem device_pin_survives_without_clean_close h q e g pin : pinned h g pin -> e<>CleanClose ->
 pinned (advance_gate h q e g pin) g pin.
Proof. intros P N. unfold advance_gate. destruct (detached (step q e) && negb (detached q)) eqn:E.
 - apply andb_true_iff in E as [D B]. apply negb_true_iff in B. apply (detach_requires_clean_close q e B) in D. tauto.
 - destruct e; auto. apply (pin_survives h g pin (Holder.Recall g)); simpl; auto. Qed.

(* An idle device samples the holder floor between bounded RPC attempts. A
   route failure alone does not close an open grant. After actual local recall,
   even a missing or delayed negative reply cannot reverse the stop request. *)
Definition stop_observed h g (remote_recall:bool) := (g <=? stopped h) || remote_recall.
Theorem route_failure_alone_does_not_stop h g : stopped h<g -> stop_observed h g false=false.
Proof. intro O. unfold stop_observed. rewrite orb_false_r. now apply Nat.leb_gt. Qed.
Theorem locally_recalled_device_stops_before_return h g pin answer : pinned h g pin ->
 stop_observed (recall h g) g answer=true /\ can_return (recall h g) g=false.
Proof. intro P. split.
 - unfold stop_observed, recall. rewrite settled_floor. apply orb_true_iff; left.
   apply Nat.leb_le, Nat.le_max_l.
 - exact (cannot_return_undrained h g pin [Holder.Recall g] P ltac:(constructor; [simpl; tauto|constructor])). Qed.

(* Two read-only devices may pin one serial. A confirmed clean close stops
   both, but can discharge only the closing attachment's use. *)
Theorem sibling_close_stops_but_cannot_return h g first other applied closed answer es :
 first<>other -> pinned h g other -> Forall (fun e=>~discharges e g other) es ->
 let after := advance_gate h (Queue 0 applied closed false) CleanClose g first in
 stop_observed after g answer=true /\ can_return (run es after) g=false.
Proof. intros D P E. change (stop_observed (end_use (recall h g) g first) g answer=true /\
 can_return (run es (end_use (recall h g) g first)) g=false). split.
 - unfold stop_observed; apply orb_true_iff; left; apply Nat.leb_le.
   assert (F:stopped (recall h g)=Nat.max g (stopped h)) by apply settled_floor.
   unfold end_use. destruct (resident (recall h g)) as [s|];
   [destruct (g =? serial (ticket s)); [rewrite settled_floor|]|]; rewrite F; apply Nat.le_max_l.
 - apply (cannot_return_undrained _ g other es); [|exact E].
   apply (pin_survives (recall h g) g other (EndUse g first)); [|simpl; tauto].
   apply (pin_survives h g other (Holder.Recall g)); simpl; tauto. Qed.

(* A sibling can have all the required immutable frames in hand. A local
   clean close, without an authority recall message, still bars publication. *)
Require BlockCacheRead.
Theorem sibling_close_refuses_staged_block h g first prior closed es root view need present :
 let after := advance_gate h (Queue 0 prior closed false) CleanClose g first in
 BlockCacheRead.complete_block (run es after) g root view need present=None.
Proof. change (BlockCacheRead.complete_block (run (EndUse g first :: es) (recall h g))
 g root view need present=None). apply BlockCacheRead.late_block_refuses, Nat.le_refl. Qed.

(* Refine CleanClose at the boundary exercised by the Linux carrier. The
   kernel's clean report and the consumer callback are distinct observations.
   Failure consumes the callback, not the attachment's lifetime pin. *)
Inductive close_phase := Serving | AwaitingConsumers | Stranded | Quiesced.
Inductive close_observation := KernelClean | KernelFailed | ConsumersGone | ConsumersRefuse.
Definition observe phase obs := match phase, obs with
 | Serving, KernelClean => AwaitingConsumers
 | Serving, KernelFailed | AwaitingConsumers, ConsumersRefuse => Stranded
 | AwaitingConsumers, ConsumersGone => Quiesced
 | _, _ => phase end.
Definition emit_close q phase obs := match phase, obs with
 | AwaitingConsumers, ConsumersGone => step q CleanClose | _, _ => q end.
Theorem device_removed_alone_never_detaches q : emit_close q Serving KernelClean=q.
Proof. reflexivity. Qed.
Theorem consumer_detach_needs_both q phase obs : detached q=false ->
 detached (emit_close q phase obs)=true ->
 phase=AwaitingConsumers /\ obs=ConsumersGone /\ pending q=0.
Proof. intros D. destruct phase,obs; cbn [emit_close]; try congruence.
 intro E. apply (detach_requires_clean_close q CleanClose D) in E. tauto. Qed.
Theorem stranded_after_any_observations es : fold_left observe es Stranded=Stranded.
Proof. induction es as [|e es IH]; [reflexivity|]. simpl. destruct e; exact IH. Qed.
Theorem refused_observer_stays_stranded es :
 fold_left observe es (observe AwaitingConsumers ConsumersRefuse)=Stranded.
Proof. apply stranded_after_any_observations. Qed.
Theorem failed_kernel_drain_stays_stranded es :
 fold_left observe es (observe Serving KernelFailed)=Stranded.
Proof. apply stranded_after_any_observations. Qed.
Theorem stranded_observer_never_emits q obs : emit_close q Stranded obs=q.
Proof. destruct obs; reflexivity. Qed.

(* Kernel TRY_STOP_DEV serializes against open. EBUSY and an expired
   wait supply no KernelClean observation. This says nothing about bytes
   copied out of a descriptor and kept by a different consumer. *)
Definition stop_observation (openers : nat) (within_budget : bool) :=
  match within_budget, openers with
  | true, 0 => Some KernelClean
  | true, S _ => None
  | false, _ => Some KernelFailed
  end.

Theorem retained_opener_cannot_advance openers :
  stop_observation (S openers) true = None.
Proof. reflexivity. Qed.

Theorem try_stop_needs_zero_openers openers budget :
  stop_observation openers budget = Some KernelClean -> openers = 0 /\ budget = true.
Proof. destruct budget, openers; simpl; try discriminate; auto. Qed.

Theorem expired_opener_wait_strands openers es :
  stop_observation openers false = Some KernelFailed /\
  fold_left observe es (observe Serving KernelFailed) = Stranded.
Proof. split; [reflexivity | apply failed_kernel_drain_stays_stranded]. Qed.

(* The read-only RPC consults one replica's applied history. A successful
   Written result supplies ExactReply. Refused mutations cannot yield a clean
   successful device drain; this projection models only the success path. *)
Require WriteHistory CommittedWrite.
Definition history_event who op hash hist :=
 match WriteHistory.recover who op hash hist with
 | Some r => match CommittedWrite.code (WriteHistory.decided r) with
   | CommittedWrite.Written => ExactReply (WriteHistory.digest r)
                               (CommittedWrite.slot (WriteHistory.decided r))
   | _ => Ambiguous end
 | None => Ambiguous end.
Theorem replica_miss_preserves_queue q who op hash hist :
 WriteHistory.recover who op hash hist=None -> step q (history_event who op hash hist)=q.
Proof. unfold history_event. intros ->. apply unknown_preserves_operand. Qed.
Theorem replica_hit_requires_applied_decision who op hash hist k i :
 history_event who op hash hist=ExactReply k i ->
 exists r, In r hist /\ WriteHistory.peer r=who /\ WriteHistory.id r=op /\ k=hash /\
  WriteHistory.digest r=hash /\ CommittedWrite.slot (WriteHistory.decided r)=i /\
  CommittedWrite.code (WriteHistory.decided r)=CommittedWrite.Written.
Proof. unfold history_event. destruct (WriteHistory.recover who op hash hist) as [r|] eqn:E; [|discriminate].
 destruct (CommittedWrite.code (WriteHistory.decided r)) eqn:C; try discriminate.
 intros [= <- <-]. pose proof (WriteHistory.historical_reply_exact _ _ _ _ _ E) as [A [B D]].
 exists r. repeat split; auto. unfold WriteHistory.recover in E.
 destruct (WriteHistory.first who op hist) as [v|] eqn:F; [|discriminate].
 destruct (Nat.eqb hash (WriteHistory.digest v)); inversion E; subst.
 clear -F. induction hist as [|x xs IH]; simpl in F; [discriminate|].
 destruct (_ && _) eqn:T in F; [inversion F; now left|right; auto]. Qed.

(* Cancellation and failed probes supply no decision. Recover the exact
   applied receipt from any replica without a Submit event. Recovery preserves
   the attachment and the original gate state, whether open or recalled. *)
Theorem resumed_replica_hit_settles_without_detach who op k hist r prior stopped misses :
 WriteHistory.recover who op k hist=Some r ->
 CommittedWrite.code (WriteHistory.decided r)=CommittedWrite.Written ->
 k<>0 -> prior<CommittedWrite.slot (WriteHistory.decided r) ->
 fold_left step (repeat Ambiguous misses ++ [history_event who op k hist])
   (Queue k prior stopped false) = Queue 0 (CommittedWrite.slot (WriteHistory.decided r)) stopped false.
Proof. intros H W K A. induction misses as [|n IH]; [|exact IH].
 cbn [repeat app fold_left]. pose proof (WriteHistory.historical_reply_exact _ _ _ _ _ H) as [_ [_ D]].
 unfold history_event; rewrite H,W,<-D. cbn [step detached pending applied closed].
 apply Nat.eqb_neq in K. apply Nat.ltb_lt in A. now rewrite K,Nat.eqb_refl,A. Qed.
Theorem recalled_origin_miss_blocks_clean_close who op k hist prior :
 WriteHistory.recover who op k hist=None -> k<>0 ->
 let after := step (Queue k prior true false) (history_event who op k hist) in
 flush after=None /\ step after CleanClose=Queue k prior true false.
Proof. intros H K; cbv zeta. rewrite (replica_miss_preserves_queue _ _ _ _ _ H).
 split; [now apply unknown_blocks_flush|]. cbn [step pending detached].
 apply Nat.eqb_neq in K. now rewrite K. Qed.

(* The socket client gets values, not the retained backing descriptor. The
   worker owns accepted requests and its device fd. An idle client or a
   partial request supplies neither publication nor consumer-join evidence. *)
Definition managed_publication h g (exact_active attachment_pinned : bool) :=
  exact_active && attachment_pinned && (stopped h <? g).
Definition managed_confirmation (joined : bool) :=
  if joined then ConsumersGone else ConsumersRefuse.

Theorem recalled_socket_cannot_publish h g a p :
  managed_publication (recall h g) g a p = false.
Proof.
  unfold managed_publication, recall. rewrite settled_floor.
  assert (F : (Nat.max g (stopped h) <? g) = false).
  { apply Nat.ltb_ge, Nat.le_max_l. }
  now rewrite F, andb_false_r.
Qed.

Theorem managed_close_requires_join_and_drain q phase joined :
  detached q = false ->
  detached (emit_close q phase (managed_confirmation joined)) = true ->
  joined = true /\ phase = AwaitingConsumers /\ pending q = 0.
Proof.
  intros D E. apply (consumer_detach_needs_both q phase _ D) in E.
  destruct E as [P [J N]]. destruct joined; simpl in J; [auto | discriminate].
Qed.

(* Numeric delete classifies the current slot while its control inode is
   exclusively locked. External removal can empty the slot, and untagged
   allocation can replace it; delegated allocation needs a shared lock and
   cannot occur until numeric delete releases the exclusive lock. *)
Inductive slot_kind := Vacant | Standalone | Delegated.
Inductive concurrent_slot_event := RemoveSlot | AddStandalone | AttemptDelegated.
Definition under_numeric_lock slot ev :=
 match ev, slot with
 | RemoveSlot, _ => Vacant
 | AddStandalone, Vacant => Standalone
 | _, _ => slot
 end.
Definition numeric_delete slot := match slot with Standalone => true | _ => false end.
Lemma numeric_lock_excludes_delegated events slot :
 slot <> Delegated -> fold_left under_numeric_lock events slot <> Delegated.
Proof.
 revert slot. induction events as [|e es IH]; intros slot H; simpl; [exact H|].
 apply IH. destruct e, slot; try discriminate; exact H.
Qed.
Theorem numeric_delete_never_retargets_delegated events slot :
 numeric_delete slot=true -> fold_left under_numeric_lock events slot <> Delegated.
Proof. intro H. apply numeric_lock_excludes_delegated. destruct slot; discriminate. Qed.

(* One managed socket request. The input and reply windows bound socket
   activity, not the intervening ublk call. The reply never authorizes
   publication: the real path checks stop and the live holder on each send. *)
Definition managed_reply now completed budget completed_io stopped live :=
 completed_io && negb stopped && live && (now <? completed + budget).
Theorem managed_reply_blocked_after_stop_or_recall now completed budget done stopped live :
 stopped=true \/ live=false -> managed_reply now completed budget done stopped live=false.
Proof. unfold managed_reply. intros [H|H]; rewrite H; destruct done, stopped, live; reflexivity. Qed.
Theorem managed_reply_budget_starts_at_io_completion submitted completed budget :
 submitted <= completed -> 0 < budget ->
 managed_reply completed completed budget true false true = true.
Proof. intros _ B. simpl. apply Nat.ltb_lt. lia. Qed.

(* Startup preflight precedes the socket, acquire and cache steps. This
   check does not supply a teardown receipt to any later failure. *)
Definition reader_start host_ready grant source_ready :=
  (host_ready, host_ready && grant, host_ready && grant && source_ready).

Theorem reader_host_refusal_spends_no_grant_or_ram grant source_ready :
  reader_start false grant source_ready = (false, false, false).
Proof. reflexivity. Qed.

Print Assumptions reader_host_refusal_spends_no_grant_or_ram.

(* A Linux writer that fails host preflight never starts its persistent
   activation or asks quorum for an immediate grant or a handoff ticket. *)
Definition writer_start host_ready handoff :=
  (host_ready, host_ready && negb handoff, host_ready && handoff).

Theorem writer_host_refusal_spends_no_activation_or_authority handoff :
  writer_start false handoff = (false, false, false).
Proof. reflexivity. Qed.

Theorem admitted_writer_keeps_its_requested_mode handoff :
  writer_start true handoff = (true, negb handoff, handoff).
Proof. reflexivity. Qed.

Print Assumptions writer_host_refusal_spends_no_activation_or_authority.
Print Assumptions admitted_writer_keeps_its_requested_mode.

(* The managed writer joins its local consumer on a normal stop. A refusal
   may instead return only an unallocated attachment whose pin was discharged.
   This is local eligibility; the exact quorum return must still commit. *)
Definition managed_writer_can_return (attempted quiesced pin_discharged : bool) :=
  pin_discharged && (negb attempted || quiesced).

Theorem unused_writer_can_return_after_pin_discharge :
  managed_writer_can_return false false true = true.
Proof. reflexivity. Qed.

Theorem attempted_writer_without_quiescence_cannot_return pin_discharged :
  managed_writer_can_return true false pin_discharged = false.
Proof. destruct pin_discharged; reflexivity. Qed.

Theorem managed_writer_cannot_return_with_a_pin attempted quiesced :
  managed_writer_can_return attempted quiesced false = false.
Proof. reflexivity. Qed.

Print Assumptions unused_writer_can_return_after_pin_discharge.
Print Assumptions attempted_writer_without_quiescence_cannot_return.
Print Assumptions managed_writer_cannot_return_with_a_pin.

(* A managed reader takes its attachment pin before the first possible
   device allocation. When it cannot reach that boundary, it can return
   after local cache disposal without manufacturing a kernel clean-close
   observation. Once it crosses the boundary, failure is not a receipt. *)
Definition managed_reader_can_return (attempted quiesced cache_gone : bool) :=
  cache_gone && (negb attempted || quiesced).

Theorem unattempted_reader_can_return_after_cache_disposal :
  managed_reader_can_return false false true = true.
Proof. reflexivity. Qed.

Theorem attempted_reader_without_quiescence_cannot_return cache_gone :
  managed_reader_can_return true false cache_gone = false.
Proof. destruct cache_gone; reflexivity. Qed.

Theorem managed_reader_cannot_return_before_cache_disposal attempted quiesced :
  managed_reader_can_return attempted quiesced false = false.
Proof. reflexivity. Qed.

(* Requesting stop after recall is independent of diagnostics. A live grant
   still requires kernel/consumer quiescence, pin discharge and quorum return. *)
Definition live_writer_recall_progress recalled quiesced pin_discharged returned output :=
  match output with
  | QueueRecall.Printed | QueueRecall.OutputError =>
      (recalled, recalled && managed_writer_can_return true quiesced pin_discharged && returned)
  end.

Theorem full_recall_pipe_preserves_stop_and_return staged recalled drained pin_discharged returned :
  live_writer_recall_progress recalled drained pin_discharged returned (QueueRecall.pipe_progress staged false) =
  (recalled, recalled && drained && pin_discharged && returned).
Proof. now destruct staged, recalled, drained, pin_discharged. Qed.

Print Assumptions full_recall_pipe_preserves_stop_and_return.

(* Reporting a discard cannot supply the matching receive completion,
   replace the device or cache evidence, or act as a quorum return. *)
Definition sink_finish_after_discard_report matched quiesced cache_gone returned output :=
  match output with
  | QueueRecall.Printed | QueueRecall.OutputError =>
      matched && managed_reader_can_return true quiesced cache_gone && returned
  end.

Theorem full_discard_pipe_preserves_exact_reader_return staged matched quiesced cache_gone returned :
  sink_finish_after_discard_report matched quiesced cache_gone returned (QueueRecall.pipe_progress staged false) =
  (matched && quiesced && cache_gone && returned).
Proof. now destruct staged, matched, quiesced, cache_gone. Qed.

Print Assumptions full_discard_pipe_preserves_exact_reader_return.

(* A failed read publishes nothing. Its trace does not change the writer
   queue or gate the failed reply on diagnostic output. *)
Definition writer_read_refusal (q:queue) output :=
  match output with
  | QueueRecall.Printed | QueueRecall.OutputError => (q, @None (list nat))
  end.

Theorem full_writer_trace_pipe_preserves_refusal (q:queue) staged :
  writer_read_refusal q (QueueRecall.pipe_progress staged false) = (q, None).
Proof. now destruct staged. Qed.

Print Assumptions full_writer_trace_pipe_preserves_refusal.

(* Preserve the backend's refusal independently of progress output. A
   refused final flush cannot supply a clean-close event or drop the pin. *)
Definition report_final_flush (result : option (option nat)) output :=
  match output with
  | QueueRecall.Printed | QueueRecall.OutputError => result
  end.

Definition writer_close_event (quiesced : bool) (reported : option (option nat)) :=
  match reported with
  | Some None => if quiesced then CleanClose else Ambiguous
  | _ => Ambiguous
  end.

Theorem reported_flush_failure_keeps_writer_pin h q g pin quiesced cause output :
  pinned h g pin ->
  let reported := report_final_flush (Some (Some cause)) output in
  reported = Some (Some cause) /\
  pinned (advance_gate h q (writer_close_event quiesced reported) g pin) g pin.
Proof.
  intros P. destruct output; cbn; split; auto;
    apply device_pin_survives_without_clean_close; auto; discriminate.
Qed.

Print Assumptions reported_flush_failure_keeps_writer_pin.
