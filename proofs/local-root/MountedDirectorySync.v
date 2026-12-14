(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Arith.PeanoNat.

(* Active directory handles contain real inode IDs for the current dataset.
   Inspect and sync under the same owner. No namespace lookup or link count
   participates after validating the handle. Dirty sync may publish a wider
   root; this model identifies the requested inode, not the commit's scope. *)
Inductive observation := Directory | Absent | Other | ReadError (errno : nat).
Inductive reply := BadHandle | NoInode | BadRecord | Failed (errno : nat) | Ack (inode : nat).

Definition fsyncdir (active : nat -> option nat) (inspect : nat -> observation)
    (pending : nat -> bool) (publish : nat -> option nat)
    (handle inode : nat) : reply :=
  match active handle with
  | Some actual =>
    if Nat.eqb actual inode then
      match inspect actual with
      | Directory =>
        if pending actual then
          match publish actual with
          | None => Ack actual
          | Some err => Failed err
          end
        else Ack actual
      | Absent => NoInode
      | Other => BadRecord
      | ReadError err => Failed err
      end
    else BadHandle
  | None => BadHandle
  end.

Theorem no_sync_without_exact_handle active inspect pending publish handle inode :
  active handle <> Some inode ->
  fsyncdir active inspect pending publish handle inode = BadHandle.
Proof.
  intro H. unfold fsyncdir. destruct (active handle) as [actual|]; auto.
  destruct (Nat.eqb_spec actual inode); congruence.
Qed.

Theorem clean_held_inode_ignores_dirty_replacement active inspect pending publish handle held new :
  active handle = Some held -> inspect held = Directory ->
  pending held = false -> pending new = true ->
  fsyncdir active inspect pending publish handle held = Ack held.
Proof. intros H I P _. unfold fsyncdir. now rewrite H, Nat.eqb_refl, I, P. Qed.

Theorem ack_is_for_held_inode active inspect pending publish handle inode ack :
  fsyncdir active inspect pending publish handle inode = Ack ack ->
  active handle = Some inode /\ ack = inode /\ inspect inode = Directory /\
  (pending inode = true -> publish inode = None).
Proof.
  unfold fsyncdir. destruct (active handle) as [actual|] eqn:H; try discriminate.
  destruct (Nat.eqb_spec actual inode); try discriminate. subst actual.
  destruct (inspect inode) eqn:I; try discriminate.
  destruct (pending inode) eqn:P.
  - destruct (publish inode) eqn:B; intro E; try discriminate.
    inversion E; subst. repeat split; auto.
  - intro E. inversion E; subst. repeat split; auto; discriminate.
Qed.

Theorem dirty_barrier_refusal_is_exact active inspect pending publish handle inode err :
  active handle = Some inode -> inspect inode = Directory ->
  pending inode = true -> publish inode = Some err ->
  fsyncdir active inspect pending publish handle inode = Failed err.
Proof. intros H I P B. unfold fsyncdir. now rewrite H, Nat.eqb_refl, I, P, B. Qed.

Theorem destroyed_directory_does_not_ack active inspect pending publish handle inode :
  active handle = Some inode -> inspect inode = Absent ->
  fsyncdir active inspect pending publish handle inode = NoInode.
Proof. intros H I. unfold fsyncdir. now rewrite H, Nat.eqb_refl, I. Qed.

Theorem failed_inode_inspection_cannot_ack active inspect pending publish handle inode err :
  active handle = Some inode -> inspect inode = ReadError err ->
  fsyncdir active inspect pending publish handle inode = Failed err.
Proof. intros H I. unfold fsyncdir. now rewrite H, Nat.eqb_refl, I. Qed.

Print Assumptions no_sync_without_exact_handle.
Print Assumptions clean_held_inode_ignores_dirty_replacement.
Print Assumptions ack_is_for_held_inode.
Print Assumptions dirty_barrier_refusal_is_exact.
Print Assumptions failed_inode_inspection_cannot_ack.
Print Assumptions destroyed_directory_does_not_ack.
