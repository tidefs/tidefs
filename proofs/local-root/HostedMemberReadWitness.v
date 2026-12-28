(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive Cut := Settled | Draft | Parked (ticket : nat).
Definition qualifies cut issuing posted old disjoint current retired :=
  current && negb retired &&
  match cut with
  | Settled => true
  | Draft => false
  | Parked live => Nat.eqb live issuing && posted && old && disjoint
  end.

Theorem no_draft_qualifies i p o d c r : qualifies Draft i p o d c r = false.
Proof. unfold qualifies. now rewrite andb_false_r. Qed.
Theorem old_ticket_cannot_qualify live issuing p o d c r :
  live <> issuing -> qualifies (Parked live) issuing p o d c r = false.
Proof. intros H. apply Nat.eqb_neq in H. unfold qualifies. rewrite H. now rewrite andb_false_r. Qed.
Theorem no_retired_pair cut i p o d c : qualifies cut i p o d c true = false.
Proof. unfold qualifies. simpl. destruct c; reflexivity. Qed.
Definition mirror_ready left right := left && right.
Theorem neither_mirror_leg_admits_alone left : mirror_ready left false = false.
Proof. apply andb_false_r. Qed.
Definition deliver qualified checksum := qualified && checksum.
Theorem delivery_needs_both q c : deliver q c = true -> q = true /\ c = true.
Proof. apply andb_true_iff. Qed.
