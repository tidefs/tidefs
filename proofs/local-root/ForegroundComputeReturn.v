(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive lane := ReadLane | WriteLane.
Definition same_lane (a b : lane) : bool :=
  match a, b with ReadLane, ReadLane | WriteLane, WriteLane => true | _, _ => false end.

Record ticket := Ticket {
  source : lane;
  pool : nat;
  owner : nat;
  slot : nat;
  use_generation : nat;
  executor_incarnation : nat
}.

Definition same_use (a b : ticket) :=
  same_lane (source a) (source b) && (pool a =? pool b) &&
  (owner a =? owner b) && (slot a =? slot b) &&
  (use_generation a =? use_generation b) &&
  (executor_incarnation a =? executor_incarnation b).

Lemma same_lane_exact a b : same_lane a b = true <-> a = b.
Proof. destruct a, b; simpl; split; congruence. Qed.

Lemma same_use_exact a b : same_use a b = true <-> a = b.
Proof.
  destruct a, b; unfold same_use; simpl.
  rewrite !andb_true_iff, !Nat.eqb_eq, same_lane_exact.
  split.
  - intros [[[[[? ?] ?] ?] ?] ?]; subst; reflexivity.
  - intro E; inversion E; subst; repeat split; reflexivity.
Qed.

(* One already-admitted continuation and one transform use. The logical
   entry includes the reserved output even while no source worker runs. *)
Inductive phase := Running | InCompute | Ready | Resumed | Released.
Record entry := Entry { use : ticket; state : phase; live : bool }.
Definition storage_held (e : entry) :=
  match state e with Released => false | _ => true end.
Definition uses_source_worker (e : entry) :=
  match state e with Running | Resumed => true | _ => false end.

Definition handoff (primitive_credit : bool) (e : entry) :=
  match e with
  | Entry k Running true => if primitive_credit then Entry k InCompute true else e
  | _ => e
  end.

Definition stop (e : entry) := Entry (use e) (state e) false.

Definition complete (reported : ticket) (drained : bool) (e : entry) :=
  match e with
  | Entry k InCompute alive =>
      if same_use k reported && drained then Entry k Ready alive else e
  | _ => e
  end.

(* The wakeup claims a source execution slot, not a second ingress entry.
   Fresh ingress availability is deliberately absent from the guard. *)
Definition resume (target : lane) (worker_free : bool) (e : entry) :=
  match e with
  | Entry k Ready true =>
      if same_lane (source k) target && worker_free then Entry k Resumed true else e
  | _ => e
  end.

Definition discard (e : entry) :=
  match e with
  | Entry k Ready false => Entry k Released false
  | _ => e
  end.

Theorem no_primitive_credit_keeps_the_request e : handoff false e = e.
Proof. destruct e as [k p alive]; destruct p, alive; reflexivity. Qed.

Theorem handoff_yields_worker_not_storage k :
  uses_source_worker (handoff true (Entry k Running true)) = false /\
  storage_held (handoff true (Entry k Running true)) = true.
Proof. split; reflexivity. Qed.

Theorem exact_drained_result_may_become_ready k reported drained alive :
  complete reported drained (Entry k InCompute alive) = Entry k Ready alive ->
  reported = k /\ drained = true.
Proof.
  simpl. destruct (same_use k reported && drained) eqn:E; [|discriminate].
  intros _. apply andb_true_iff in E as [K D]. apply same_use_exact in K. auto.
Qed.

Theorem owner_loss_and_undrained_report_keep_storage k reported :
  discard (complete reported false (stop (Entry k InCompute true))) = Entry k InCompute false.
Proof. simpl. now rewrite andb_false_r. Qed.

Theorem drained_dead_owner_can_discard_but_not_resume k target free :
  let result := complete k true (stop (Entry k InCompute true)) in
  resume target free result = Entry k Ready false /\
  storage_held (discard result) = false.
Proof.
  assert (Same : same_use k k = true) by now apply same_use_exact.
  cbn -[same_use]. rewrite Same. split; reflexivity.
Qed.

Theorem only_original_lane_and_free_worker_can_resume k target free :
  resume target free (Entry k Ready true) = Entry k Resumed true ->
  target = source k /\ free = true.
Proof.
  simpl. destruct (same_lane (source k) target && free) eqn:E; [|discriminate].
  intros _. apply andb_true_iff in E as [L F]. apply same_lane_exact in L. auto.
Qed.

Theorem resume_reuses_the_exact_drained_entry k :
  let waiting := handoff true (Entry k Running true) in
  let ready := complete k true waiting in
  storage_held ready = true /\
  resume (source k) true ready = Entry k Resumed true.
Proof.
  assert (Same : same_use k k = true) by now apply same_use_exact.
  assert (Lane : same_lane (source k) (source k) = true) by now apply same_lane_exact.
  cbn -[same_use same_lane]. rewrite Same. cbn -[same_lane]. rewrite Lane. auto.
Qed.

Theorem unavailable_source_worker_keeps_result k target :
  resume target false (Entry k Ready true) = Entry k Ready true.
Proof. simpl. now rewrite andb_false_r. Qed.

Theorem a_second_result_cannot_resurrect_a_resumed_entry k reported drained alive :
  complete reported drained (Entry k Resumed alive) = Entry k Resumed alive.
Proof. reflexivity. Qed.
