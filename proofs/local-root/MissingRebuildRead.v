(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith Lia.

(* Inputs to the mounted chunk reader. The strict current receipt read has
   checked the attached target's copy, length and digest. In the mismatch
   path, Pool separately checks durable lifecycle and historical receipts;
   the filesystem still checks the expected chunk checksum and identity. *)
Record ReadEvidence := {
  exact_missing_rebuild : bool;
  successor_matches_candidate : bool;
  exact_predecessor_receipt : bool;
  same_receipted_payload : bool;
  strict_current_read : bool;
  chunk_matches_manifest : bool
}.

Definition accept (expected observed : nat) (e : ReadEvidence) : bool :=
  negb (expected =? 0) && strict_current_read e && chunk_matches_manifest e &&
  ((expected =? observed) ||
    ((expected <? observed) && exact_missing_rebuild e &&
      successor_matches_candidate e && exact_predecessor_receipt e &&
      same_receipted_payload e)).

Theorem no_read_without_strict_authority_and_manifest : forall expected observed e,
  accept expected observed e = true ->
  expected <> 0 /\ strict_current_read e = true /\ chunk_matches_manifest e = true.
Proof.
  intros expected observed e H. unfold accept in H.
  repeat rewrite andb_true_iff in H. destruct H as [[[Hnz Hread] Hchunk] _].
  apply negb_true_iff, Nat.eqb_neq in Hnz. auto.
Qed.

Theorem ordinary_read_requires_exact_generation : forall expected observed e,
  exact_missing_rebuild e = false ->
  accept expected observed e = true -> expected = observed.
Proof.
  intros expected observed e Hmode H. unfold accept in H.
  rewrite Hmode in H. repeat rewrite andb_false_r in H. rewrite orb_false_r in H.
  repeat rewrite andb_true_iff in H. destruct H as [[[ _ _] _] Hsame]. now apply Nat.eqb_eq.
Qed.

Theorem advanced_generation_requires_the_exact_same_payload_transition :
  forall expected observed e, expected <> observed -> accept expected observed e = true ->
  expected < observed /\ exact_missing_rebuild e = true /\
  successor_matches_candidate e = true /\ exact_predecessor_receipt e = true /\
  same_receipted_payload e = true.
Proof.
  intros expected observed e Hneq H. unfold accept in H.
  apply Nat.eqb_neq in Hneq. rewrite Hneq, orb_false_l in H.
  repeat rewrite andb_true_iff in H.
  destruct H as [_ [[[[Hnew Hmode] Hcandidate] Hreceipt] Hbytes]].
  apply Nat.ltb_lt in Hnew. auto.
Qed.

Theorem verified_rebuild_prefix_can_serve_the_manifest : forall expected observed,
  0 < expected < observed ->
  accept expected observed
    {| exact_missing_rebuild := true; successor_matches_candidate := true;
       exact_predecessor_receipt := true; same_receipted_payload := true;
       strict_current_read := true; chunk_matches_manifest := true |} = true.
Proof.
  intros expected observed [Hnonzero Hnew]. unfold accept; simpl.
  assert (Hnz : (expected =? 0) = false) by (apply Nat.eqb_neq; lia).
  apply Nat.ltb_lt in Hnew. rewrite Hnz, Hnew. simpl. now rewrite orb_true_r.
Qed.

Print Assumptions no_read_without_strict_authority_and_manifest.
Print Assumptions ordinary_read_requires_exact_generation.
Print Assumptions advanced_generation_requires_the_exact_same_payload_transition.
Print Assumptions verified_rebuild_prefix_can_serve_the_manifest.
