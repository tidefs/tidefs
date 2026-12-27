(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

(* A poll bit routes to a lane and slot in one unchanged snapshot. It does
   not authenticate a result. The host attempt denotes the full bound ticket,
   and [unique] denotes the kernel request within this session. *)
Inductive lane := ReadLane | WriteLane.
Record identity := Identity { unique : nat; attempt : nat }.
Definition same (a b : identity) :=
  (unique a =? unique b) && (attempt a =? attempt b).

Definition source_at (snapshot : lane -> nat -> option identity) l i :=
  if i <? 32 then snapshot l i else None.

Theorem no_poll_bit_outside_a_lane snapshot l i :
  32 <= i -> source_at snapshot l i = None.
Proof. intros H. unfold source_at. apply Nat.ltb_ge in H. now rewrite H. Qed.

Inductive slot := Empty | Held (id : identity) (reply_live : bool).
Inductive action := Interrupt (target : nat) (can_reply_eintr : bool) | Expire | Destroy
  | Collect (result : identity) (terminal : bool).
Inductive outcome := NoReply | Interrupted | TimedOut | Teardown | ResultReply.

Definition if_live (live : bool) (reply : outcome) := if live then reply else NoReply.

(* When the reply is spent, the worker can still own the lease. Destroy
   transfers unresolved custody to teardown, not to the free slot state. *)
Definition step s event : slot * outcome :=
  match s with
  | Empty => (Empty, NoReply)
  | Held id live =>
      match event with
      | Interrupt target can_reply_eintr =>
          if (target =? unique id) && can_reply_eintr
          then (Held id false, if_live live Interrupted)
          else (s, NoReply)
      | Expire => (Held id false, if_live live TimedOut)
      | Destroy => (Held id false, if_live live Teardown)
      | Collect result terminal =>
          if same id result && terminal then (Empty, if_live live ResultReply)
          else (s, NoReply)
      end
  end.

Theorem wrong_interrupt_keeps_reply id live target can_reply_eintr :
  target <> unique id ->
  step (Held id live) (Interrupt target can_reply_eintr) = (Held id live, NoReply).
Proof. intros H. cbn [step]. apply Nat.eqb_neq in H. now rewrite H. Qed.

Theorem unsafe_interrupt_keeps_definitive_reply id :
  step (Held id true) (Interrupt (unique id) false) = (Held id true, NoReply).
Proof. cbn [step]. now rewrite Nat.eqb_refl. Qed.

Theorem cancellation_spends_reply_not_custody id :
  step (Held id true) (Interrupt (unique id) true) = (Held id false, Interrupted) /\
  step (Held id true) Expire = (Held id false, TimedOut) /\
  step (Held id true) Destroy = (Held id false, Teardown).
Proof. cbn. rewrite Nat.eqb_refl. repeat split. Qed.

Theorem spent_reply_stays_spent id event :
  snd (step (Held id false) event) = NoReply.
Proof.
  destruct event as [target can_reply_eintr | | | result terminal]; cbn [step snd].
  - now destruct ((target =? unique id) && can_reply_eintr).
  - reflexivity.
  - reflexivity.
  - now destruct (same id result && terminal).
Qed.

Theorem collection_releases_only_exact_terminal_custody id live result terminal reply :
  step (Held id live) (Collect result terminal) = (Empty, reply) ->
  result = id /\ terminal = true.
Proof.
  cbn [step]. destruct (same id result && terminal) eqn:H; [|discriminate].
  intros _. apply andb_true_iff in H as [I T].
  unfold same in I. apply andb_true_iff in I as [U A].
  apply Nat.eqb_eq in U. apply Nat.eqb_eq in A.
  destruct id, result. cbn in U, A. subst. auto.
Qed.

(* At a poll boundary, stop wins even over disconnect and deadline. When
   both kernel and worker are readable, examine one frame: an interrupt or
   destroy invalidates this snapshot, while ordinary ingress shares the turn. *)
Inductive turn := End | KernelOnly | DeadlineOnly | Completions | KernelAndCompletions | Sleep.
Definition next_turn (stop disconnect expired kernel wake : bool) :=
  if stop then End else if disconnect then KernelOnly else
  if expired && kernel then DeadlineOnly else
  if kernel then (if wake then KernelAndCompletions else KernelOnly) else
  if expired || wake then Completions else Sleep.

Inductive frame := Control | Ordinary | RetryReceive.
Inductive callback := Dispatch | Consume.
Definition shared_turn f : list callback :=
  match f with
  | Control => [Dispatch]
  | Ordinary => [Consume; Dispatch]
  | RetryReceive => [Consume]
  end.

Theorem stop_wins disconnect expired kernel wake :
  next_turn true disconnect expired kernel wake = End.
Proof. reflexivity. Qed.

Theorem deadline_wins_over_readable_ingress wake :
  next_turn false false true true wake = DeadlineOnly.
Proof. reflexivity. Qed.

Theorem wake_needs_no_new_ingress :
  next_turn false false false false true = Completions.
Proof. reflexivity. Qed.

Theorem continuous_ordinary_ingress_and_ready_results_share_the_turn :
  next_turn false false false true true = KernelAndCompletions /\
  shared_turn Ordinary = [Consume; Dispatch].
Proof. split; reflexivity. Qed.

Theorem control_never_uses_its_old_snapshot :
  shared_turn Control = [Dispatch].
Proof. reflexivity. Qed.

(* Mask only the shared device's input readiness. A registered stop or a
   transport failure is still visible; a queued control frame is not. *)
Definition poll_input (pause deadline watched : bool) :=
  negb (pause && (deadline || watched)).

Definition admission_turn pause deadline watched stop disconnect expired kernel wake :=
  next_turn stop disconnect expired (poll_input pause deadline watched && kernel) wake.

Theorem pause_without_a_wake_source_does_not_mask_input :
  poll_input true false false = true.
Proof. reflexivity. Qed.

Theorem pause_does_not_mask_shutdown pause deadline watched expired kernel wake :
  admission_turn pause deadline watched true true expired kernel wake = End /\
  admission_turn pause deadline watched false true expired kernel wake = KernelOnly.
Proof. split; reflexivity. Qed.

Theorem paused_kernel_readiness_alone_does_not_wake deadline watched :
  (deadline || watched) = true ->
  admission_turn true deadline watched false false false true false = Sleep.
Proof. intros H. unfold admission_turn, poll_input. now rewrite H. Qed.

Theorem paused_input_does_not_delay_completions deadline watched expired wake :
  (deadline || watched) = true -> (expired || wake) = true ->
  admission_turn true deadline watched false false expired true wake = Completions.
Proof.
  intros A B. unfold admission_turn, poll_input. rewrite A.
  cbn [negb andb next_turn]. now rewrite andb_false_r, B.
Qed.

(* Model one already-ordered kernel stream, including its own priority for
   interrupts. Completion callbacks never consume or reorder these frames. *)
Definition take_ingress {A : Type} (t : turn) (queued : list A) : option A * list A :=
  match t, queued with
  | KernelOnly, head :: tail | KernelAndCompletions, head :: tail => (Some head, tail)
  | _, _ => (None, queued)
  end.

Theorem paused_completion_then_reopen_preserves_the_next_frame {A : Type} (head : A) tail :
  let queued := head :: tail in
  let paused := admission_turn true false true false false false true true in
  let reopened := admission_turn false false true false false false true false in
  take_ingress paused queued = (None, queued) /\
  take_ingress reopened (snd (take_ingress paused queued)) = (Some head, tail).
Proof. split; reflexivity. Qed.

(* O_SYNC and O_DSYNC retain the write reply through exactly the same
   failure-bearing boundary as FSYNC. Interrupt is no longer cancellation
   once the semantic edit has been accepted. *)
Module SynchronousWrite.
Inductive result := Hold | Written (n : nat) | Failed (errno : nat).
Definition complete n barrier := match barrier with
  | None => Hold | Some 0 => Written n | Some (S e) => Failed (S e)
  end.
Theorem written_only_after_barrier n r count :
  complete n r = Written count -> r = Some 0 /\ count = n.
Proof. destruct r as [[|e]|]; cbn; intros H; inversion H; auto. Qed.
Theorem preserve_failure n e : complete n (Some (S e)) = Failed (S e).
Proof. reflexivity. Qed.
Print Assumptions written_only_after_barrier.
Print Assumptions preserve_failure.
End SynchronousWrite.

(* The provider port is polled for hangup independently of pending work.
   No read of its status packet is allowed on the liveness subscription. *)
Module Disconnect.
Definition observe (fenced hung_up : bool) := orb fenced hung_up.
Definition eligible (fenced hung_up : bool) := negb (observe fenced hung_up).
Theorem hangup_fences_even_idle old : eligible old true = false.
Proof. now destruct old. Qed.
Theorem no_late_unfence later : eligible true later = false.
Proof. reflexivity. Qed.
Print Assumptions hangup_fences_even_idle.
Print Assumptions no_late_unfence.
End Disconnect.

(* FUSE writeback can carry a guessed handle. A missing descriptor cannot
   be upgraded into a newly opened handle by delayed WRITE completion. *)
Module DelayedWriteback.
From Stdlib Require Import Arith Bool.
Definition unchanged (missing : bool) g g' flags flags' :=
  missing && (g =? g') && (flags =? flags').
Theorem no_late_binding missing g g' f f' :
  unchanged missing g g' f f' = true -> missing = true /\ g = g' /\ f = f'.
Proof.
  unfold unchanged. rewrite !andb_true_iff, !Nat.eqb_eq. tauto.
Qed.
Print Assumptions no_late_binding.
End DelayedWriteback.

(* There is a place to return every accepted preparation independently of
   file order. A younger input cannot strand an older edit by holding the
   last execution slot until the older edit is allowed to apply. *)
Module InputReturn.
From Stdlib Require Import Arith Bool Lia.
Record custody := State { waiting : nat; executing : nat; prepared : nat }.
Definition held s := waiting s + executing s + prepared s.
Definition collect w e p := State w e (S p).
Definition applicable (ordered exact stopped : bool) := ordered && exact && negb stopped.
Theorem collection_needs_no_new_credit w e p :
  held (collect w e p) = held (State w (S e) p) /\ executing (collect w e p) = e.
Proof. unfold held, collect. cbn. lia. Qed.
Theorem receipt_is_not_application exact stopped : applicable false exact stopped = false.
Proof. reflexivity. Qed.
Theorem grant_is_prepaid w e p limit : held (State w (S e) p) <= limit ->
  prepared (collect w e p) <= limit.
Proof. unfold held, collect. cbn. lia. Qed.
Print Assumptions collection_needs_no_new_credit.
Print Assumptions receipt_is_not_application.
Print Assumptions grant_is_prepaid.
End InputReturn.

(* Native backpressure is per class until the bounded undispatched queue
   cannot retain one more maximum-size receive. A paid WRITE is dispatched
   at once (or returned on rejection), never left in that queue. *)
Module FrameCredit.
Inductive queue := Read | Write | Edit | Control.
Definition room (q : queue) (r e w : bool) :=
  match q with Read => r | Write => e && w | Edit => e | Control => true end.
Inductive decision := Dispatch | Reserve | Hold.
Definition take q r e w ordered :=
  if ordered && room q r e w then
    match q with Write => Reserve | _ => Dispatch end
  else Hold.
Theorem write_needs_both r e w ordered :
  take Write r e w ordered = Reserve <-> ordered = true /\ e = true /\ w = true.
Proof. destruct e, w, ordered; cbn; intuition discriminate. Qed.
Theorem one_saturated_lane r e w : take Read true e w true = Dispatch /\
  take Control r e w true = Dispatch /\ take Write r e false true = Hold.
Proof. destruct e; repeat split. Qed.
Theorem ordered_hold q r e w : take q r e w false = Hold.
Proof. reflexivity. Qed.
Theorem no_charge_if_deferred q r e w ordered :
  take q r e w ordered = Hold -> take q r e w ordered <> Reserve.
Proof. intros ->. discriminate. Qed.
Print Assumptions write_needs_both.
Print Assumptions one_saturated_lane.
End FrameCredit.

(* The adapter cannot see a frame still held by the native receiver.
   Anything taking a dirty-set cut must follow that FIFO. A guessed
   writeback fh may only use the adapter's temporary-open rule after
   checking the same absence again, not a handle opened in between. *)
Module WritebackBoundary.
Inductive request := Read | Input | Flush | Release | Cut.
Definition gate (r : request) (prior same barrier : bool) :=
  match r with Cut => negb prior | _ => negb (same || barrier) end.
Definition fallback (same absent live turn : bool) :=
  negb same && absent && live && turn.
Theorem no_early_cut same barrier : gate Cut true same barrier = false.
Proof. reflexivity. Qed.
Theorem close_follows_input r prior :
  (r = Flush \/ r = Release) -> gate r prior true false = false.
Proof. intros [H | H]; subst r; reflexivity. Qed.
Theorem no_displaced_open earlier absent live turn :
  fallback earlier absent live turn = true ->
  earlier = false /\ absent = true /\ live = true /\ turn = true.
Proof. unfold fallback. rewrite !andb_true_iff, negb_true_iff. tauto. Qed.
Print Assumptions no_early_cut.
Print Assumptions close_follows_input.
Print Assumptions no_displaced_open.
End WritebackBoundary.

Module InputNotAccepted.
(* An outstanding native write has only a charged input. A synchronous
   write is retyped at acceptance, before another request can observe it. *)
Inductive stage := Input (sync : bool) | Seal | Cut | Releasing.
Definition passes (target : nat) (prior : nat * stage) :=
  negb (Nat.eqb target (fst prior)) &&
  match snd prior with Input false => true | _ => false end.
Theorem no_crossed_obligation target prior inode op :
  forallb (passes target) prior = true -> In (inode,op) prior ->
  target <> inode /\ op = Input false.
Proof.
  intros accepted member. apply forallb_forall with (x := (inode,op)) in accepted; auto.
  unfold passes in accepted. cbn in accepted. apply andb_true_iff in accepted as [different only].
  apply negb_true_iff, Nat.eqb_neq in different. split; auto.
  destruct op as [sync | | |]; try discriminate. destruct sync; congruence.
Qed.
Theorem one_other_input a b : a <> b -> forallb (passes b) [(a, Input false)] = true.
Proof. intro other. unfold passes; simpl. rewrite (proj2 (Nat.eqb_neq b a) (not_eq_sym other)). reflexivity. Qed.
Print Assumptions no_crossed_obligation.
Print Assumptions one_other_input.
End InputNotAccepted.

Module CutInterrupt.
(* A reply withdrawn before its cut does not release a handle and cannot
   return a lease while projection or selector work remains. *)
Definition withdraw (wanted unique : nat) (cleanup started : bool) :=
  Nat.eqb wanted unique && negb cleanup && negb started.
Lemma withdraw_exact wanted unique cleanup started :
  withdraw wanted unique cleanup started = true ->
  wanted = unique /\ cleanup = false /\ started = false.
Proof.
  unfold withdraw. rewrite !andb_true_iff, Nat.eqb_eq, !negb_true_iff. tauto.
Qed.
Print Assumptions withdraw_exact.
End CutInterrupt.

Module ReadOnlyBoundary.
(* A read-only session can share the same import as a real writer. It
   validates handles and the live fence, but cannot select anything. *)
Inductive route := Reject | Validate | Park | Publish.
Definition choose (ro alive ordered ticket : bool) :=
  if negb alive then Reject else if negb ordered then Park
  else if ro then Validate else if ticket then Publish else Park.
Theorem no_readonly_publisher live ordered ticket :
  choose true live ordered ticket <> Publish.
Proof. destruct live, ordered; discriminate. Qed.
Theorem independent_of_ticket ticket : choose true true true ticket = Validate.
Proof. reflexivity. Qed.
Theorem no_writable_bypass live ordered : choose false live ordered false <> Publish.
Proof. destruct live, ordered; discriminate. Qed.
Print Assumptions no_readonly_publisher.
Print Assumptions independent_of_ticket.
Print Assumptions no_writable_bypass.
End ReadOnlyBoundary.

Module PageFill.
(* A kernel page fill on a write-only handle is not an ordinary read.
   The extra open has a shorter life, not a wider grant. *)
Definition lend (writeback write_only checked_open : bool) :=
  writeback && write_only && checked_open.
Definition reply wb wr opened same_file same_loan :=
  lend wb wr opened && same_file && same_loan.
Theorem no_user_read wr fresh file loan : reply false wr fresh file loan = false.
Proof. reflexivity. Qed.
Theorem exact_authority wb wr opened file loan :
  reply wb wr opened file loan = true ->
  wb = true /\ wr = true /\ opened = true /\ file = true /\ loan = true.
Proof. destruct wb, wr, opened, file, loan; cbn; intuition discriminate. Qed.
(* Only the handle that performed the authoritative write can carry its
   requested barrier. A temporary open is not the guessed descriptor. *)
Definition can_defer (owned synchronous temporary : bool) :=
  owned && synchronous && negb temporary.
Theorem no_guess owned sync : can_defer owned sync true = false.
Proof. destruct owned, sync; reflexivity. Qed.
Print Assumptions no_user_read.
Print Assumptions exact_authority.
Print Assumptions no_guess.
(* A temporary read never spends the pinned writer's last release.
   Do not retire a different incarnation in either slot. *)
Definition dispose (writer loan : bool) := writer && loan.
Lemma retire_loan_only w l : dispose w l = true -> w = true /\ l = true.
Proof. unfold dispose. apply andb_true_iff. Qed.
Print Assumptions retire_loan_only.
End PageFill.

Module NativeDirtyProjection.
(* A qualified native buffered write has an authoritative engine result
   and only the boundary-tagged adapter range. FLUSH is not that boundary. *)
Inductive projection := NoneOwned | RangeOnly | Mirrors.
Definition project (accepted qualified : bool) :=
  if accepted then if qualified then RangeOnly else Mirrors else NoneOwned.

Definition retire (owned : projection) (terminal_success covered : bool) :=
  if terminal_success && covered then NoneOwned else owned.

Theorem qualified_publishes_only_range : project true true = RangeOnly.
Proof. reflexivity. Qed.
Theorem other_modes_keep_mirrors : project true false = Mirrors.
Proof. reflexivity. Qed.
Theorem weak_or_failed_flush_keeps_range covered :
  retire (project true true) false covered = RangeOnly.
Proof. reflexivity. Qed.
Theorem prior_barrier_cannot_clear_later_range terminal_success :
  retire (project true true) terminal_success false = RangeOnly.
Proof. destruct terminal_success; reflexivity. Qed.
Theorem exact_success_retires_range : retire (project true true) true true = NoneOwned.
Proof. reflexivity. Qed.
End NativeDirtyProjection.

Module ReadContinuation.
Inductive observation := NoCredit | Stale | Unsupported | Fault.
Inductive next := Retry (verified : nat) | Rebind | Guarded | Fail.
Definition advance (seen : observation) (verified : nat) :=
  match seen with
  | NoCredit => Retry verified
  | Stale => Rebind
  | Unsupported => Guarded
  | Fault => Fail
  end.
Definition may_inline (live held : bool) (step : next) :=
  match step with Guarded => live && held | _ => false end.
Theorem refusal_keeps_verified_rows n : advance NoCredit n = Retry n.
Proof. reflexivity. Qed.
Theorem stale_or_failed_never_falls_back n live held :
  may_inline live held (advance Stale n) = false /\
  may_inline live held (advance Fault n) = false.
Proof. split; reflexivity. Qed.
Theorem compatibility_requires_held_exclusion live held n :
  may_inline live held (advance Unsupported n) = true -> live = true /\ held = true.
Proof. simpl. apply andb_true_iff. Qed.
Definition read_ceiling (native supplied : nat) := Nat.min native supplied.
Theorem offered_readahead_never_expands_native n s : read_ceiling n s <= n.
Proof. apply Nat.le_min_l. Qed.
End ReadContinuation.

Module ReleaseDuty.
(* The last kernel RELEASE is not the earlier FLUSH. A dirty adapter
   projection can survive a successful seal. It is not a write ticket. *)
Inductive route := Guarded | Linked | ReadOnly | Dispose | Wait | Reject.
Definition choose (expired linked buffered forced requested direct writeback permit : bool) :=
  if expired then Dispose else
  if linked && negb (buffered || forced || requested || direct || writeback) then Linked
  else if permit then Guarded else Wait.
Definition may_write (which : route) := match which with Guarded => true | _ => false end.
(* An absent writeback guess is not a handle. Only a genuinely empty slot
   may enter its guarded compatibility route. Disposal needs exact identity. *)
Definition choose_bound (ordered exact absent read_only expired linked buffered forced requested direct writeback permit : bool) :=
  if negb ordered then Wait else
  if exact then
    if expired then Dispose else
    if read_only then ReadOnly else choose false linked buffered forced requested direct writeback permit
  else if absent && writeback && negb (expired || read_only) then
    if permit then Guarded else Wait
  else Reject.
Theorem no_early_retire exact absent ro e l b f r d w p :
  choose_bound false exact absent ro e l b f r d w p = Wait.
Proof. reflexivity. Qed.
Theorem displaced_slot_never_retires ro e l b f r d w p :
  choose_bound true false false ro e l b f r d w p = Reject.
Proof. reflexivity. Qed.
Theorem readonly_exact_never_writes a e l b f r d w p :
  may_write (choose_bound true true a true e l b f r d w p) = false.
Proof. destruct e; reflexivity. Qed.
Theorem expired_disposes l b f r d w p : choose true l b f r d w p = Dispose.
Proof. reflexivity. Qed.
Theorem guarded_only e l b f r d w p :
  may_write (choose e l b f r d w p) = true -> e = false /\ p = true.
Proof. destruct e; [discriminate|]. unfold choose. destruct (_ && _); [discriminate|].
  destruct p; simpl; intuition congruence. Qed.
Theorem linked_has_no_work e l b f r d w p : choose e l b f r d w p = Linked ->
  l = true /\ b = false /\ f = false /\ r = false /\ d = false /\ w = false.
Proof. destruct e; [discriminate|]. unfold choose. destruct (_ && _) eqn:E.
  - apply andb_true_iff in E. destruct E as [-> E]. apply negb_true_iff in E.
    repeat rewrite orb_false_iff in E. intuition.
  - destruct p; discriminate.
Qed.
Print Assumptions expired_disposes.
Print Assumptions guarded_only.
Print Assumptions linked_has_no_work.
Print Assumptions no_early_retire.
Print Assumptions displaced_slot_never_retires.
Print Assumptions readonly_exact_never_writes.
End ReleaseDuty.

Module WindowCredit.
(* A worker can retire under a busy owner if the import pays for the
   returned projection. Neither a timestamp nor delivery is implied. *)
Inductive place := Provider | Returned | Delivered | Refused.
Definition transfer (verified immediate paid : bool) :=
  if verified then if immediate then Delivered else if paid then Returned else Provider
  else Refused.
Lemma hold_requires_credit v i p : transfer v i p = Returned -> v = true /\ p = true.
Proof. destruct v,i,p; cbn; intuition discriminate. Qed.
Lemma no_early_delivery v p : transfer v false p <> Delivered.
Proof. destruct v,p; discriminate. Qed.
Print Assumptions hold_requires_credit.
Print Assumptions no_early_delivery.
End WindowCredit.

Module FileSealAhead.
(* A file sync may prepare behind one selecting request. Its error, too,
   belongs to the original descriptor and dirty frontier; selection and
   reply wait until that predecessor is gone. *)
Inductive permission := Wait | Prepare | Execute.
Definition choose (ordered disjoint only_selector direct_file : bool) :=
  if ordered then Execute else
    if disjoint && only_selector && direct_file then Prepare else Wait.
Definition may_reply p := match p with Execute => true | _ => false end.
Theorem ordered_ack d s f : may_reply (choose false d s f) = false.
Proof. unfold choose. destruct (d && s && f); reflexivity. Qed.
Theorem exact_predecessor o d s f : choose o d s f = Prepare ->
  o = false /\ d = true /\ s = true /\ f = true.
Proof. destruct o,d,s,f; cbn; intuition discriminate. Qed.
Theorem no_same_inode s f : choose false false s f = Wait.
Proof. reflexivity. Qed.
Print Assumptions ordered_ack.
Print Assumptions exact_predecessor.
Print Assumptions no_same_inode.
End FileSealAhead.
