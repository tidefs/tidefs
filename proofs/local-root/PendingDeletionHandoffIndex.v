(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

Record Handoff := row {
  subject : nat; route : nat; generation : nat;
  committed : bool; receipt : nat; carriers : list nat
}.

Definition for_subject key r := Nat.eqb (subject r) key.
Definition for_route class r := Nat.eqb (route r) class.
Definition bucket key class rows := filter (for_route class) (filter (for_subject key) rows).
Definition hides floor r := committed r && (floor <=? generation r).

Lemma exists_filter {A} (p q : A -> bool) rows :
  existsb q (filter p rows) = existsb (fun r => p r && q r) rows.
Proof. induction rows as [|r rows IH]; simpl; [reflexivity|].
  destruct (p r); simpl; now rewrite IH. Qed.

Theorem indexed_hide_is_exact key class floor rows :
  existsb (hides floor) (bucket key class rows) =
  existsb (fun r => for_subject key r && (for_route class r && hides floor r)) rows.
Proof. unfold bucket. now rewrite !exists_filter. Qed.

Theorem greatest_committed_suffices floor high low :
  generation low <= generation high ->
  committed high = true -> hides floor low = true -> hides floor high = true.
Proof. unfold hides. intros H G L. rewrite G. simpl.
  apply andb_true_iff in L as [_ L]. apply Nat.leb_le in L.
  apply Nat.leb_le. eapply Nat.le_trans; eassumption. Qed.

Definition promote r := row (subject r) (route r) (generation r) true (receipt r) (carriers r).
Theorem promotion_preserves_copy_authority r :
  receipt (promote r) = receipt r /\ carriers (promote r) = carriers r /\
  generation (promote r) = generation r.
Proof. repeat split. Qed.

Print Assumptions indexed_hide_is_exact.
Print Assumptions greatest_committed_suffices.
Print Assumptions promotion_preserves_copy_authority.
