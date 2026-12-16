(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* The caller has already sealed and read back the prepared witness. One
   owner retains the exact predecessor and receipt through the handoff. *)
Inductive phase := Prepared | NormalsWritten | Verified | Installed | Fenced.

Definition write_normals p exact first second :=
  match p with
  | Prepared => if exact && first && second then NormalsWritten else Fenced
  | _ => p
  end.

Definition verify p durable first second witness :=
  match p with
  | NormalsWritten => if durable && first && second && witness then Verified else Fenced
  | _ => p
  end.

Definition accept p (live parked : nat) :=
  match p with
  | Verified => if live =? parked then Installed else Fenced
  | _ => p
  end.

Theorem submitted_normals_do_not_install live parked :
  accept NormalsWritten live parked = NormalsWritten.
Proof. reflexivity. Qed.

Theorem accept_requires_both_writes_one_barrier_and_all_readbacks
    live parked exact wrote_first wrote_second durable first second witness :
  accept (verify (write_normals Prepared exact wrote_first wrote_second)
    durable first second witness) live parked = Installed ->
  live = parked /\ exact = true /\ wrote_first = true /\ wrote_second = true /\
  durable = true /\ first = true /\ second = true /\ witness = true.
Proof.
  destruct exact, wrote_first, wrote_second, durable, first, second, witness;
    cbn; try discriminate.
  destruct (live =? parked) eqn:E; [|discriminate].
  intros _. apply Nat.eqb_eq in E. subst parked. repeat split.
Qed.

Theorem failed_barrier_cannot_install_or_retry live parked a b c :
  let failed := accept (verify NormalsWritten false a b c) live parked in
  failed = Fenced /\ write_normals failed true true true = Fenced.
Proof. split; reflexivity. Qed.

Print Assumptions accept_requires_both_writes_one_barrier_and_all_readbacks.
Print Assumptions failed_barrier_cannot_install_or_retry.

(* One descriptor handoff. A failed or missing result after posting is
   uncertain even if the currently observed live choice is unchanged. *)
Inductive custody := Unposted | Posted (ticket : nat) | Settled | Uncertain.

Definition settle own (received : nat) (terminal durable : bool) :=
  match own with
  | Posted ticket =>
      if terminal then
        if (ticket =? received) && durable then Settled else Uncertain
      else Uncertain
  | _ => own
  end.

Definition may_retry own :=
  match own with Unposted => true | _ => false end.

Theorem no_local_retry_after_posting ticket received terminal durable :
  may_retry (settle (Posted ticket) received terminal durable) = false.
Proof. destruct terminal; simpl; [now destruct ((ticket =? received) && durable) | reflexivity]. Qed.

Theorem ownership_loss_is_not_positive_settlement ticket received durable :
  settle (Posted ticket) received false durable = Uncertain.
Proof. reflexivity. Qed.

Theorem settlement_requires_exact_terminal ticket received terminal durable :
  settle (Posted ticket) received terminal durable = Settled ->
  ticket = received /\ terminal = true /\ durable = true.
Proof.
  destruct terminal; [|discriminate]. simpl.
  destruct ((ticket =? received) && durable) eqn:H; [|discriminate].
  apply andb_true_iff in H as [E D]. apply Nat.eqb_eq in E. auto.
Qed.

Print Assumptions no_local_retry_after_posting.
Print Assumptions settlement_requires_exact_terminal.

(* The live writer closes admission while old immutable data stays readable.
   Loss is different from a still-pending attempt. *)
Inductive admission := Available | Pending (attempt : nat) | Reopen.
Inductive completion := NotReady | ConnectionLost | Terminal (attempt : nat) (durable : bool).

Definition collect a c :=
  match a, c with
  | Pending _, NotReady => a
  | Pending _, ConnectionLost => Reopen
  | Pending expected, Terminal received durable =>
      if (expected =? received) && durable then Available else Reopen
  | _, _ => a
  end.

Definition admits_mutation a :=
  match a with Available => true | _ => false end.

Theorem no_ready_status_keeps_admission_closed attempt :
  collect (Pending attempt) NotReady = Pending attempt /\
  admits_mutation (Pending attempt) = false.
Proof. split; reflexivity. Qed.

Theorem collecting_cannot_reopen_failed_admission c :
  collect Reopen c = Reopen.
Proof. now destruct c. Qed.

Theorem pending_can_only_open_after_exact_durable_result attempt c :
  collect (Pending attempt) c = Available -> c = Terminal attempt true.
Proof.
  destruct c as [| |received durable]; simpl; try discriminate.
  destruct ((attempt =? received) && durable) eqn:H; [|discriminate].
  apply andb_true_iff in H as [E D]. apply Nat.eqb_eq in E. now subst.
Qed.

Print Assumptions pending_can_only_open_after_exact_durable_result.

(* The worker result is necessary but does not, by itself, fund the Pool tail. *)
Definition completes_pool (a : admission) c (exact_receipt quiet high_water : bool) :=
  match a, collect a c with
  | Pending _, Available => exact_receipt && quiet && high_water
  | _, _ => false
  end.

Theorem completion_requires_the_same_receipt_and_final_barrier attempt c receipt quiet bound :
  completes_pool (Pending attempt) c receipt quiet bound = true ->
  c = Terminal attempt true /\ receipt = true /\ quiet = true /\ bound = true.
Proof.
  unfold completes_pool.
  destruct (collect (Pending attempt) c) eqn:E; try discriminate.
  intros H. apply pending_can_only_open_after_exact_durable_result in E.
  repeat rewrite andb_true_iff in H. tauto.
Qed.

Print Assumptions completion_requires_the_same_receipt_and_final_barrier.

(* The runtime still owns its canonical predecessor and the post-Pool tail. *)
Definition runtime_installs (a : admission) c (exact_receipt quiet high_water live tail : bool) :=
  completes_pool a c exact_receipt quiet high_water && live && tail.

Theorem completed_pool_cannot_install_if_runtime_tail_fails a c receipt quiet bound live :
  runtime_installs a c receipt quiet bound live false = false.
Proof. unfold runtime_installs. now rewrite andb_false_r. Qed.

Theorem installing_runtime_requires_verified_pool_and_unchanged_predecessor attempt c receipt quiet bound live tail :
  runtime_installs (Pending attempt) c receipt quiet bound live tail = true ->
  c = Terminal attempt true /\ live = true /\ tail = true.
Proof.
  unfold runtime_installs. repeat rewrite andb_true_iff.
  intros [[H L] T]. apply completion_requires_the_same_receipt_and_final_barrier in H.
  tauto.
Qed.

Print Assumptions installing_runtime_requires_verified_pool_and_unchanged_predecessor.

(* The filesystem queues and acknowledges effects only for an exact live
   candidate and after its own tail. Dropping the owner is not publication. *)
Definition filesystem_installs runtime queue_exact abandoned :=
  runtime && queue_exact && negb abandoned.

Definition filesystem_acknowledges runtime queue_exact abandoned tail barrier :=
  filesystem_installs runtime queue_exact abandoned && tail && barrier.

Theorem no_queue_install_on_unsettled_runtime queue_exact abandoned :
  filesystem_installs false queue_exact abandoned = false.
Proof. reflexivity. Qed.

Theorem abandoned_attempt_does_not_ack runtime queue_exact tail barrier :
  filesystem_acknowledges runtime queue_exact true tail barrier = false.
Proof. unfold filesystem_acknowledges, filesystem_installs. simpl. now rewrite andb_false_r. Qed.

Theorem filesystem_ack_requires_installed_queue_and_finished_barrier runtime queue_exact abandoned tail barrier :
  filesystem_acknowledges runtime queue_exact abandoned tail barrier = true ->
  runtime = true /\ queue_exact = true /\ abandoned = false /\ tail = true /\ barrier = true.
Proof.
  unfold filesystem_acknowledges, filesystem_installs. repeat rewrite andb_true_iff.
  intros [[[[R Q] A] T] B]. apply negb_true_iff in A. tauto.
Qed.

Print Assumptions filesystem_ack_requires_installed_queue_and_finished_barrier.
