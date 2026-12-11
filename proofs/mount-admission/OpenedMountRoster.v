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

(* The adapter supplies the verified handle, not the result of a second
   lookup by path. Assume the held handle still refers to the same medium
   while ownership is retained. Root validation is an independent step. *)
Section MemberRead.
  Context {Handle Path Root : Type}.
  Variable read_root : Handle -> option Root.

  Definition admitted_read (held : option Handle) (_ : Path -> option Handle) :=
    match held with
    | Some handle => read_root handle
    | None => None
    end.

  Theorem held_read_ignores_path_replacement held before after :
    admitted_read held before = admitted_read held after.
  Proof. reflexivity. Qed.

  Theorem selected_root_requires_held_member held paths root :
    admitted_read held paths = Some root ->
    exists handle, held = Some handle /\ read_root handle = Some root.
  Proof. destruct held; simpl; intros H; [eexists; eauto|discriminate]. Qed.
End MemberRead.
