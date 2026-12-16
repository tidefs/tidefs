(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)

(* The wake is not an export request or a Linux stop result. A producer
   publishes the request/result before ringing. The serving queue reads
   the doorbell only after an observed poll completion and rechecks its
   control sources before it can wait again. The timeout remains a
   fallback if no notification is available. The model assumes a private
   level-triggered counter, and does not model kernel wait or scheduling. *)
From Stdlib Require Import Bool.

Inductive StopResult := Unanswered | BusyOrFailed | KernelStopped.
Record State := S {
  request : bool;
  result : StopResult;
  readable : bool;
  recheck_due : bool
}.

Definition publish_request s :=
  S true (result s) (readable s) (recheck_due s).
Definition publish_result s r :=
  S (request s) r (readable s) (recheck_due s).
Definition ring s := S (request s) (result s) true (recheck_due s).
Definition consume_wake s := S (request s) (result s) false true.
Definition check_sources s := (request s, result s).
Definition wait_allowed s := negb (recheck_due s).
Definition finish_check s := S (request s) (result s) (readable s) false.

Definition detach_reply s (tags_retired final_flush : bool) :=
  match result s with
  | KernelStopped => tags_retired && final_flush
  | Unanswered | BusyOrFailed => false
  end.

Theorem consume_preserves_sources s :
  check_sources (consume_wake s) = check_sources s.
Proof. reflexivity. Qed.

Theorem coalesced_wakes_keep_both_sources s r :
  check_sources
    (consume_wake (ring (publish_result (ring (publish_request s)) r))) =
  (true, r).
Proof. reflexivity. Qed.

Theorem wake_before_arm_is_readable s : readable (ring s) = true.
Proof. reflexivity. Qed.

Theorem queue_rechecks_before_waiting s :
  wait_allowed (consume_wake s) = false /\
  wait_allowed (finish_check (consume_wake s)) = true.
Proof. split; reflexivity. Qed.

Theorem notification_does_not_authorize_detach s retired flushed :
  detach_reply (ring s) retired flushed = detach_reply s retired flushed /\
  detach_reply (consume_wake s) retired flushed = detach_reply s retired flushed.
Proof. split; reflexivity. Qed.

Theorem detach_requires_kernel_stop_retirement_and_flush s retired flushed :
  detach_reply s retired flushed = true ->
  result s = KernelStopped /\ retired = true /\ flushed = true.
Proof.
  destruct s as [req res bell due]; destruct res; simpl; try discriminate.
  intros H; apply andb_true_iff in H; auto.
Qed.

(* Poll completion belongs to the ring, but not to a real FETCH or
   COMMIT_AND_FETCH submission, including the last teardown sweep. *)
Inductive Completion := Doorbell | Tag.
Definition retire (n : nat) c := match c with Tag => pred n | Doorbell => n end.

Theorem wake_never_retires_tag n : retire n Doorbell = n.
Proof. reflexivity. Qed.

Print Assumptions wake_never_retires_tag.
Print Assumptions consume_preserves_sources.
Print Assumptions coalesced_wakes_keep_both_sources.
Print Assumptions wake_before_arm_is_readable.
Print Assumptions queue_rechecks_before_waiting.
Print Assumptions notification_does_not_authorize_detach.
Print Assumptions detach_requires_kernel_stop_retirement_and_flush.
