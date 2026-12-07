(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool.
Require Import Holder Reservations.
Import ListNotations.

(* One authenticated operation key (principal, incarnation, grant, operation
   ID and leaf), one dataset. Roots and request digests are abstract exact
   identities. Only the committed command is run, never an uncommitted suffix.
   The result slot represents the lookup for that key, not a last-write cache. *)
Definition writer_open b w g := existsb (fun r => exact w g r && negb (closing r) &&
  match right (issued r) with Write => true | Read => false end) (rows b).
Lemma marked_closed b w g : writer_open (start_recall b w g) w g = false.
Proof. unfold writer_open,start_recall. simpl. induction (rows b) as [|r rs IH]; simpl; auto.
 rewrite IH, orb_false_r. unfold mark. destruct (exact w g r) eqn:E; simpl; [now rewrite andb_false_r|now rewrite E]. Qed.
Inductive status := Written | Closed | WrongRoot | Conflict.
Record outcome := Outcome { slot:nat; root:nat; code:status }.
Record image := Image { current:nat; saved:option (nat*outcome) }.
Definition apply_write b w g pos digest before after img :=
 match saved img with
 | Some (old,o) => (img, if old =? digest then o else Outcome pos (current img) Conflict)
 | None => let o := if writer_open b w g then
          if before =? current img then Outcome pos after Written else Outcome pos (current img) WrongRoot
          else Outcome pos (current img) Closed in (Image (root o) (Some (digest,o)),o)
 end.
Theorem recalled_write_no_change b w g p d base next img :
 current (fst (apply_write (start_recall b w g) w g p d base next img)) = current img.
Proof. unfold apply_write; destruct (saved img) as [[k o]|]; simpl; auto. now rewrite marked_closed. Qed.
Theorem changed_root_requires_open_writer b w g p d base next img :
 current (fst (apply_write b w g p d base next img)) <> current img ->
 writer_open b w g=true /\ base=current img /\ saved img=None.
Proof. unfold apply_write. destruct (saved img) as [[k o]|]; simpl; [tauto|].
 destruct (writer_open b w g); simpl; [|tauto]. destruct (Nat.eqb_spec base (current img)); simpl; tauto. Qed.
Theorem saved_result_survives_retry b w g p d base next img old :
 saved img=Some (d,old) -> apply_write b w g p d base next img=(img,old).
Proof. intro H. unfold apply_write. now rewrite H,Nat.eqb_refl. Qed.
Theorem first_decision_deduplicates b b' w g p p' d base next img :
 saved img=None -> let '(s,o) := apply_write b w g p d base next img in
 apply_write b' w g p' d base next s=(s,o).
Proof. intros E. unfold apply_write. rewrite E. simpl. now rewrite Nat.eqb_refl. Qed.
