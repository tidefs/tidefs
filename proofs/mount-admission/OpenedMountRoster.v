(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.

(* Each tuple denotes a Pool identity, topology, or selected leaf identity.
   The runtime compares the roster in assembly order, including each
   selected leaf's path and identity. *)
Section Mount.
  Context {identity : Type}.
  Variable equal : identity -> identity -> bool.
  Hypothesis equal_exact : forall a b, equal a b = true -> a = b.

  Definition accept (checks : list (identity * identity)) :=
    forallb (fun pair => equal (fst pair) (snd pair)) checks.

  Definition writes_labels verified readonly checks :=
    verified && negb readonly && accept checks.

  Theorem activation_requires_every_opened_identity verified readonly checks expected opened :
    writes_labels verified readonly checks = true ->
    In (expected, opened) checks -> expected = opened.
  Proof.
    unfold writes_labels, accept. rewrite !andb_true_iff.
    intros [_ Matches] Present. apply forallb_forall with (x := (expected, opened)) in Matches;
      [now apply equal_exact|exact Present].
  Qed.

  Theorem a_single_mismatched_label_refuses_before_activation verified readonly checks expected opened :
    In (expected, opened) checks -> expected <> opened ->
    writes_labels verified readonly checks = false.
  Proof.
    intros Present Different. destruct (writes_labels verified readonly checks) eqn:Writes;
      [exfalso; apply Different; eapply activation_requires_every_opened_identity; eassumption|reflexivity].
  Qed.
End Mount.
