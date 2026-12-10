(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import List Arith Bool Lia.
Import ListNotations.

(* The flat encoder and radix leaves carry the same sorted references.
   Admission grants against the old keys plus every potentially dirty key.
   Framing, sorting and construction of that union are outside this model. *)
Section Promotion.
Context {Ref : Type}.
Variables old edit : nat -> option Ref.
Definition select q := match edit q with Some r => Some r | None => old q end.
Definition in_map q := select q <> None.
Definition possible (dirty : list nat) q := old q <> None \/ In q dirty.

Lemma retained_reference q : edit q = None -> select q = old q.
Proof. unfold select. now intros ->. Qed.
Lemma edit_wins q r : edit q = Some r -> select q = Some r.
Proof. unfold select. now intros ->. Qed.
Lemma no_unreserved_key dirty :
  (forall q, edit q <> None -> In q dirty) ->
  forall q, in_map q -> possible dirty q.
Proof.
  unfold in_map, select, possible. intros H q M.
  destruct (edit q) eqn:E; [right; apply H; congruence|now left].
Qed.

(* Any occupied page at any actual level is charged by the possible
   union: a shallower root cannot introduce a page at a higher level. *)
Variable page_of : nat -> nat -> nat.
Lemma no_unreserved_page dirty actual_height planned_height level page :
  (forall q, edit q <> None -> In q dirty) ->
  level < actual_height -> actual_height <= planned_height ->
  (exists q, in_map q /\ page_of level q = page) ->
  level < planned_height /\ exists q, possible dirty q /\ page_of level q = page.
Proof.
  intros H L B [q [Q P]]. split; [lia|]. exists q. split; [eapply no_unreserved_key; eassumption|assumption].
Qed.
End Promotion.

Definition frame_count data pages := 3 + data + pages.
Lemma bounded_promotion_fits staged_data staged_pages charged_data charged_pages media redo :
  staged_data <= charged_data -> staged_pages <= charged_pages ->
  frame_count charged_data charged_pages <= Nat.min media redo ->
  frame_count staged_data staged_pages <= media /\
  frame_count staged_data staged_pages <= redo.
Proof. intros D P B. apply Nat.min_glb_iff in B. unfold frame_count in *. lia. Qed.

Print Assumptions retained_reference.
Print Assumptions no_unreserved_key.
Print Assumptions no_unreserved_page.
Print Assumptions bounded_promotion_fits.
