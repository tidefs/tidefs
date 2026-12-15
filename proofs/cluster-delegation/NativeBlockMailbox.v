(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* One local disk lifetime with one request. The holder validates a quorum
   decision; a local sequence is not a logical operation ID or authority.
   These transitions serialize stop, final copy and request completion in
   the kernel. A physical fence and exact quorum return are outside the
   mailbox. A tombstone is local evidence only, not a drain permit. *)
Inductive slot := Idle | Sent (seq : nat) | Ready (seq : nat).
Record mailbox := Mailbox {
  attachment : nat;
  cursor : nat;
  closed : bool;
  work : slot;
  joined : bool;
  openers : nat
}.
Definition issue m :=
  match closed m, work m with
  | false, Idle => Mailbox (attachment m) (S (cursor m)) false
                          (Sent (S (cursor m))) false (openers m)
  | _, _ => m
  end.
Definition put m epoch seq exact :=
  match closed m, work m with
  | false, Sent s =>
      if andb exact (andb (epoch =? attachment m) (seq =? s))
      then Mailbox (attachment m) (cursor m) false (Ready s) false (openers m)
      else m
  | _, _ => m
  end.
Definition stop m := Mailbox (attachment m) (cursor m) true (work m) false (openers m).
Definition complete m :=
  match closed m, work m with
  | false, Ready _ => (Mailbox (attachment m) (cursor m) false Idle false (openers m), true)
  | _, _ => (m, false)
  end.
(* Only the joined work-queue owner can record that the stopped request
   ended with failure. It does not settle a possibly applied write. *)
Definition drain m worker_joined :=
  if andb (closed m) worker_joined
  then Mailbox (attachment m) (cursor m) true Idle true (openers m)
  else m.
Definition returnable m (settled consumers_gone : bool) :=
  match work m with
  | Idle => closed m && joined m && (openers m =? 0) && settled && consumers_gone
  | _ => false
  end.

Theorem native_stopped_mailbox_cannot_issue m : issue (stop m) = stop m.
Proof. reflexivity. Qed.
Theorem native_stopped_mailbox_cannot_stage m epoch seq exact :
  put (stop m) epoch seq exact = stop m.
Proof. reflexivity. Qed.
Theorem native_stopped_mailbox_cannot_copy_even_ready m :
  complete (stop m) = (stop m, false).
Proof. reflexivity. Qed.
Theorem native_stage_needs_exact_live_request m epoch seq exact :
  put m epoch seq exact <> m ->
  closed m = false /\ work m = Sent seq /\ epoch = attachment m /\ exact = true.
Proof.
  unfold put; destruct (closed m) eqn:C, (work m) as [|s|s] eqn:W;
    try (intros H; exfalso; apply H; reflexivity).
  destruct (exact && ((epoch =? attachment m) && (seq =? s))) eqn:P;
    try (intros H; exfalso; apply H; reflexivity).
  apply andb_true_iff in P as [E X]. apply andb_true_iff in X as [A S].
  apply Nat.eqb_eq in A, S. subst. auto.
Qed.
Theorem native_detach_needs_join_not_just_stop m :
  returnable (stop m) true true = false.
Proof. unfold returnable, stop; destruct (work m); reflexivity. Qed.
Theorem native_detach_needs_settled_consumer_free_view m settled gone :
  returnable m settled gone = true ->
  work m = Idle /\ closed m = true /\ joined m = true /\ openers m = 0 /\ settled = true /\ gone = true.
Proof.
  unfold returnable. destruct (work m); try discriminate.
  rewrite !andb_true_iff, Nat.eqb_eq. tauto.
Qed.
Theorem native_draining_cannot_publish_or_settle_unknown m :
  complete (drain (stop m) true) = (drain (stop m) true, false) /\
  returnable (drain (stop m) true) false true = false.
Proof.
  split; [reflexivity|]. unfold drain, stop, returnable; cbn. now rewrite andb_false_r.
Qed.

Print Assumptions native_stopped_mailbox_cannot_issue.
Print Assumptions native_stopped_mailbox_cannot_stage.
Print Assumptions native_stopped_mailbox_cannot_copy_even_ready.
Print Assumptions native_stage_needs_exact_live_request.
Print Assumptions native_detach_needs_join_not_just_stop.
Print Assumptions native_detach_needs_settled_consumer_free_view.
Print Assumptions native_draining_cannot_publish_or_settle_unknown.

(* The holder serializes its recall and the kernel publication syscall.
   Staging may race either stop but cannot expose a result on its own. *)
Definition publish m (grant_open : bool) := if grant_open then complete m else (m, false).

Theorem native_recalled_holder_cannot_publish m : publish m false = (m, false).
Proof. reflexivity. Qed.
Theorem native_kernel_gate_still_needed m open_grant :
  publish (stop m) open_grant = (stop m, false).
Proof. destruct open_grant; reflexivity. Qed.
Theorem native_publish_needs_both_gates m grant_open :
  snd (publish m grant_open) = true -> grant_open = true /\ closed m = false.
Proof.
  unfold publish; destruct grant_open; try discriminate.
  unfold complete; destruct (closed m), (work m); try discriminate; auto.
Qed.
Print Assumptions native_recalled_holder_cannot_publish.
Print Assumptions native_kernel_gate_still_needed.
Print Assumptions native_publish_needs_both_gates.
