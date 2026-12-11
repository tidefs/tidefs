(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

Section MountedPrefix.
Context {operation : Type}.

(* Operations include data and namespace changes. Fold the history using
   the same interpreter for every observation. An acknowledged suffix
   need not be crash-durable, but a live refusal must not undo it. *)
Record Owner := {
  stable : list operation;
  pending : list operation;
  fenced : bool;
}.
Definition visible o := stable o ++ pending o.

Inductive Publication :=
  | RefusedBeforeSelection
  | UncertainSelection
  | VerifiedSelection.

Definition finish o request result :=
  match result with
  | RefusedBeforeSelection => o
  | UncertainSelection =>
      {| stable := stable o; pending := pending o; fenced := true |}
  | VerifiedSelection =>
      {| stable := visible o ++ request; pending := []; fenced := fenced o |}
  end.

Definition cold_candidates o request result :=
  match result with
  | RefusedBeforeSelection => [stable o]
  | UncertainSelection => [stable o; visible o ++ request]
  | VerifiedSelection => [visible o ++ request]
  end.

Theorem no_space_preserves_acknowledged_prefix o request :
  visible (finish o request RefusedBeforeSelection) = visible o /\
  cold_candidates o request RefusedBeforeSelection = [stable o].
Proof. repeat split; reflexivity. Qed.

Theorem refusing_with_whole_group_rollback_is_wrong o :
  pending o <> [] -> stable o <> visible o.
Proof.
  intros H Hwhole. unfold visible in Hwhole.
  apply H. apply (app_inv_head (stable o)).
  now rewrite app_nil_r.
Qed.

Theorem failed_force_of_already_acknowledged_prefix_leaves_it_live o :
  visible (finish o [] RefusedBeforeSelection) = visible o.
Proof. reflexivity. Qed.

Theorem successful_force_is_visible_and_cold o request :
  visible (finish o request VerifiedSelection) = visible o ++ request /\
  cold_candidates o request VerifiedSelection = [visible o ++ request].
Proof. split; [unfold visible at 1; simpl; apply app_nil_r | reflexivity]. Qed.

Theorem uncertainty_cannot_grant_new_mutations o request :
  fenced (finish o request UncertainSelection) = true /\
  cold_candidates o request UncertainSelection = [stable o; visible o ++ request].
Proof. repeat split; reflexivity. Qed.
End MountedPrefix.

Section ForegroundPreparation.
Context {operation : Type}.

(* Before the new write enters the mutation group, only the previously
   acknowledged prefix may be forced. Reclamation changes placement only.
   The write is still selected or refused at its ordinary admission boundary. *)
Theorem refused_first_write_after_prefix_force (o : @Owner operation) request :
  let settled := finish o [] VerifiedSelection in
  visible (finish settled request RefusedBeforeSelection) = visible o /\
  cold_candidates settled request RefusedBeforeSelection = [visible o].
Proof.
  simpl. unfold visible. simpl.
  now repeat rewrite app_nil_r.
Qed.
End ForegroundPreparation.
Print Assumptions refused_first_write_after_prefix_force.
