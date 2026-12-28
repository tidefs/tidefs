(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One already selected retirement cursor. No borrowed append space:
   charge handoff, deletion, selector, all private writers and their
   still outstanding control frames, before crediting any released byte. *)
Record quote := { room : nat; controls : nat; consume : nat }.
Definition fits held maximum q := consume q + held + maximum <=? room q.
Definition grant (private idle : bool) held maximum members :=
  private && idle && forallb (fits held maximum) members.
Theorem room_remains private idle held maximum members q :
  grant private idle held maximum members = true -> In q members ->
  controls q <= maximum -> held + controls q <= room q - consume q.
Proof. unfold grant. rewrite andb_true_iff, forallb_forall.
  intros [_ all] atq. specialize (all q atq). unfold fits in all.
  apply Nat.leb_le in all. lia. Qed.
Theorem no_live_install private held maximum members :
  grant private false held maximum members = false.
Proof. now destruct private. Qed.
Definition advance cursor n (funded protected selected : bool) :=
  if funded && negb protected && selected then cursor + n else cursor.
Theorem refusal_keeps_cursor cursor n protected selected :
  advance cursor n false protected selected = cursor.
Proof. reflexivity. Qed.
Theorem held_keeps_cursor cursor n funded selected :
  advance cursor n funded true selected = cursor.
Proof. now destruct funded. Qed.
Theorem interrupted_keeps_cursor cursor n funded protected :
  advance cursor n funded protected false = cursor.
Proof. now destruct funded, protected. Qed.
Print Assumptions room_remains.
Print Assumptions no_live_install.
Print Assumptions refusal_keeps_cursor.
Print Assumptions held_keeps_cursor.
Print Assumptions interrupted_keeps_cursor.

(* Even a quiet selector cannot lend space owned by another operation. *)
Definition private_cut (exact_ticket raw_pins paid_graph all_volume : bool) :=
  exact_ticket && negb raw_pins && negb paid_graph && all_volume.
Theorem no_live_pin ticket paid volume : private_cut ticket true paid volume = false.
Proof. unfold private_cut. now destruct ticket. Qed.
Theorem no_paid_graph ticket pins volume : private_cut ticket pins true volume = false.
Proof. unfold private_cut. now destruct ticket, pins. Qed.
Theorem a_mixed_debit_cannot_authorize ticket pins paid : private_cut ticket pins paid false = false.
Proof. unfold private_cut. now rewrite andb_false_r. Qed.
