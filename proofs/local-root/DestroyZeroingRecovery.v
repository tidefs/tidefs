(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool List.
Import ListNotations.

(* The adapter establishes [exact] using the retained Store identities,
   capacities and a complete roster digest. A durable, matching witness is
   independent of either discovery area. Torn witnesses don't match. *)
Definition may_zero confirmed exclusive exact all_witnesses terminal_or_erasing supported layouts_valid :=
  confirmed && exclusive && exact && all_witnesses && terminal_or_erasing && supported && layouts_valid.

Theorem no_zero_without_full_authority c e r w t s l :
  may_zero c e r w t s l = true ->
  c = true /\ e = true /\ r = true /\ w = true /\ t = true /\ s = true /\ l = true.
Proof. unfold may_zero. repeat rewrite andb_true_iff. intuition. Qed.

Theorem unsupported_label_fences_witnessed_zeroing c e r w t l :
  may_zero c e r w t false l = false.
Proof. unfold may_zero. now rewrite andb_false_r. Qed.

Theorem invalid_label_layout_fences_witnessed_zeroing c e r w t s :
  may_zero c e r w t s false = false.
Proof. unfold may_zero. apply andb_false_r. Qed.

Inductive discovery := LiveLabel | Tombstone | Torn | Blank.
Definition importable l := match l with LiveLabel => true | _ => false end.
Definition zero l := match l with LiveLabel => LiveLabel | _ => Blank end.
Theorem zero_preserves_terminal_refusal l : importable l = false ->
  importable (zero l) = false.
Proof. now destruct l. Qed.

Record Member := { label : discovery; witness : bool }.
Definition erase m := {| label := zero (label m); witness := witness m |}.
Theorem cut_after_any_zero_prefix_preserves_intent done waiting :
  forallb witness (done ++ waiting) = true ->
  forallb witness (map erase done ++ waiting) = true.
Proof.
  repeat rewrite forallb_app. intros H. apply andb_true_iff in H as [D W].
  apply andb_true_iff. split; [|exact W]. clear W. induction done as [|m tail IH].
  - reflexivity.
  - simpl in *. now apply andb_true_iff in D as [-> D]; rewrite IH.
Qed.

Print Assumptions no_zero_without_full_authority.
Print Assumptions unsupported_label_fences_witnessed_zeroing.
Print Assumptions invalid_label_layout_fences_witnessed_zeroing.
Print Assumptions zero_preserves_terminal_refusal.
Print Assumptions cut_after_any_zero_prefix_preserves_intent.

(* A verified retry can report the admitted identity even when no discovery
   label remains. A refused or incomplete operation has no success receipt. *)
Definition destroy_receipt (confirmed : option nat) (completed : bool) :=
  if completed then confirmed else None.

Theorem destroy_receipt_carries_only_completed_identity confirmed completed uuid :
  destroy_receipt confirmed completed = Some uuid <->
  completed = true /\ confirmed = Some uuid.
Proof. destruct completed; cbn; intuition discriminate. Qed.

Print Assumptions destroy_receipt_carries_only_completed_identity.
