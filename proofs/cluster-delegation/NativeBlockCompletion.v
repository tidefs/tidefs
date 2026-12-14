(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool PeanoNat Lia.

(* One ordered native blk-mq queue. The quorum queue decides a logical
   operation; only the kernel gate can publish its result to a request.
   A staged result is not authority to touch bio pages. Each event below
   linearizes under the same kernel gate; this model does not prove that
   the kernel callbacks use it or that a successful stop fences hardware. *)
Inductive operation := Read | StableWrite | Flush.
Definition same_op wanted got :=
  match wanted, got with
  | Read, Read | StableWrite, StableWrite | Flush, Flush => true
  | _, _ => false
  end.
Lemma same_op_exact wanted got : same_op wanted got = true <-> wanted = got.
Proof. destruct wanted, got; cbn; intuition congruence. Qed.
Record request := Request {
  attachment : nat;
  sequence : nat;
  kind : operation;
  length : nat
}.
Definition matches wanted got :=
  (attachment wanted =? attachment got) && (sequence wanted =? sequence got) &&
  same_op (kind wanted) (kind got) && (length wanted =? length got).
Lemma matches_exact wanted got : matches wanted got = true <-> wanted = got.
Proof.
  destruct wanted as [a s k l], got as [a' s' k' l']; unfold matches; cbn.
  rewrite !andb_true_iff, !Nat.eqb_eq, same_op_exact. intuition congruence.
Qed.
Record gate := Gate {
  incarnation : nat;
  last_sequence : nat;
  stopped : bool;
  pending : option request
}.
Definition new_request g tag op bytes :=
  Request (incarnation g) tag op bytes.
Definition submit g tag op bytes :=
  match stopped g, pending g with
  | false, None =>
      if last_sequence g <? tag then
        Gate (incarnation g) tag false (Some (new_request g tag op bytes))
      else g
  | _, _ => g
  end.
Definition recall g := Gate (incarnation g) (last_sequence g) true (pending g).
Definition complete g got exact_decision :=
  match stopped g, pending g with
  | false, Some wanted =>
      if exact_decision && matches wanted got then
        (Gate (incarnation g) (last_sequence g) false None, true)
      else (g, false)
  | _, _ => (g, false)
  end.

(* Giving back the pin also needs an exact terminal disposition for anything
   pending, a positive drain observation, and no opener or other consumer.
   None of the latter observations follows just from queue state. *)
Definition reconcile g got exact_terminal :=
  match stopped g, pending g with
  | true, Some wanted =>
      if exact_terminal && matches wanted got then
        Gate (incarnation g) (last_sequence g) true None
      else g
  | _, _ => g
  end.
Definition can_return g (active_openers : nat) (joined no_other_consumers : bool) :=
  match pending g with
  | Some _ => false
  | None => stopped g && (active_openers =? 0) && joined && no_other_consumers
  end.
Definition replace g (fresh : nat) exact_return :=
  if exact_return && (incarnation g <? fresh) then Gate fresh 0 false None else g.

Theorem native_success_needs_open_exact_attachment g got decided :
  snd (complete g got decided) = true ->
  stopped g = false /\ pending g = Some got /\ decided = true.
Proof.
  unfold complete. destruct (stopped g), (pending g) as [wanted|]; try discriminate.
  destruct (decided && matches wanted got) eqn:E; try discriminate.
  intros _. apply andb_true_iff in E as [D M]. apply matches_exact in M.
  subst. auto.
Qed.
Theorem native_recall_blocks_publication g got decided :
  complete (recall g) got decided = (recall g, false).
Proof. reflexivity. Qed.
Theorem native_recall_blocks_dispatch g tag op bytes :
  submit (recall g) tag op bytes = recall g.
Proof. reflexivity. Qed.
Theorem native_recall_blocks_return_with_pending g req opens joined consumers :
  pending g = Some req -> can_return (recall g) opens joined consumers = false.
Proof. intro H. unfold can_return, recall; cbn. now rewrite H. Qed.
Theorem native_wrong_terminal_keeps_pending g got decided wanted :
  pending g = Some wanted -> (decided = false \/ wanted <> got) ->
  reconcile g got decided = g.
Proof.
  intros P E. unfold reconcile. rewrite P. destruct (stopped g); [|reflexivity].
  destruct (decided && matches wanted got) eqn:M; [|reflexivity].
  apply andb_true_iff in M as [D M]. apply matches_exact in M.
  exfalso. destruct E as [F|N]; [congruence|exact (N M)].
Qed.
Theorem native_reconcile_cannot_publish_or_clear_recall g got settled :
  stopped g = true -> stopped (reconcile g got settled) = true /\
  snd (complete (reconcile g got settled) got true) = false.
Proof.
  intro R. assert (S : stopped (reconcile g got settled) = true).
  { unfold reconcile. rewrite R. destruct (pending g) as [wanted|]; [|exact R].
    destruct (settled && matches wanted got); [reflexivity|exact R]. }
  split; [exact S|]. unfold complete. now rewrite S.
Qed.
Theorem native_no_quorum_return_no_replacement g fresh : replace g fresh false = g.
Proof. reflexivity. Qed.
Theorem native_return_needs_positive_observations g opens joined consumers :
  can_return g opens joined consumers = true ->
  pending g = None /\ stopped g = true /\ opens = 0 /\ joined = true /\ consumers = true.
Proof.
  unfold can_return. destruct (pending g); try discriminate.
  rewrite !andb_true_iff, Nat.eqb_eq. tauto.
Qed.
Theorem native_return_refused_by_an_opener g opens joined consumers :
  can_return g (S opens) joined consumers = false.
Proof. unfold can_return. destruct (pending g), (stopped g), joined, consumers; reflexivity. Qed.
Theorem native_rejects_reused_sequence g tag op bytes :
  tag <= last_sequence g -> submit g tag op bytes = g.
Proof.
  intro H. unfold submit. destruct (stopped g), (pending g); try reflexivity.
  apply Nat.ltb_ge in H. now rewrite H.
Qed.
Theorem native_replacement_rejects_delayed_result old fresh tag op bytes got decided :
  attachment got = incarnation old -> incarnation old < fresh ->
  snd (complete (submit (replace old fresh true) tag op bytes) got decided) = false.
Proof.
  intros E L. unfold replace. rewrite andb_true_l.
  assert (F : (incarnation old <? fresh) = true) by now apply Nat.ltb_lt.
  rewrite F.
  destruct tag as [|tag]; [reflexivity|].
  change (snd (complete (Gate fresh (S tag) false
     (Some (Request fresh (S tag) op bytes))) got decided) = false).
  destruct (snd (complete (Gate fresh (S tag) false
     (Some (Request fresh (S tag) op bytes))) got decided)) eqn:C;
    [|reflexivity].
  apply native_success_needs_open_exact_attachment in C as [_ [P _]].
  assert (A : fresh = attachment got).
  { inversion P. reflexivity. }
  lia.
Qed.
