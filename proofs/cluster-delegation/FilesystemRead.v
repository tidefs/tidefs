(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool PeanoNat.

(* The authority barrier precedes a single observation of grant, cursor,
   selected namespace and bytes. A verified miss is not a transport refusal. *)
Inductive observation := Missing | Found (inode size : nat).
Definition observe majority writer root expected verified (value : observation) :=
  if majority && writer && (root =? expected) && verified then Some value else None.
Definition publish open exact (value : option observation) :=
  if open && exact then value else None.

Theorem filesystem_observation_requires_majority_and_exact_selected_root majority writer root expected verified value output :
  observe majority writer root expected verified value = Some output ->
  majority = true /\ writer = true /\ root = expected /\ verified = true /\ output = value.
Proof.
  unfold observe. destruct (majority && writer && (root =? expected) && verified) eqn:E; [|discriminate].
  repeat rewrite andb_true_iff in E. destruct E as [[[A B] C] D].
  apply Nat.eqb_eq in C. intros H. inversion H. auto.
Qed.

Theorem filesystem_recall_or_wrong_reply_prevents_publication open exact value output :
  publish open exact value = Some output -> open = true /\ exact = true /\ value = Some output.
Proof.
  unfold publish. destruct (open && exact) eqn:E; [|discriminate].
  apply andb_true_iff in E. tauto.
Qed.
