(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia Sorting.Permutation.
Import ListNotations.

(* One funded, immutable plan and one preparation phase. A slot identifies
   the full obligation (object, policy, role, allocation, bytes); the second
   coordinate is the actual destination of its group. Not completions. *)
Definition row := (nat * nat)%type.
Definition plan n (target : nat -> nat) : list row :=
  map (fun i => (i, target i)) (seq 0 n).
Definition route_ok n target (r : row) :=
  (fst r <? n) && (snd r =? target (fst r)).
Fixpoint unique (slots : list nat) :=
  match slots with
  | [] => true
  | i :: rest => if in_dec Nat.eq_dec i rest then false else unique rest
  end.
Definition accepts n target (rows : list row) :=
  (length rows =? n) && unique (map fst rows) && forallb (route_ok n target) rows.

Lemma unique_exact slots : unique slots = true <-> NoDup slots.
Proof.
  induction slots as [|i rest IH].
  - split; [constructor|reflexivity].
  - simpl. rewrite NoDup_cons_iff. destruct (in_dec Nat.eq_dec i rest).
    + split; [discriminate|tauto].
    + tauto.
Qed.

Lemma route_exact n target r :
  route_ok n target r = true <-> In r (plan n target).
Proof.
  destruct r as [i d]. unfold route_ok, plan. cbn [fst snd].
  rewrite andb_true_iff, Nat.ltb_lt, Nat.eqb_eq, in_map_iff.
  split.
  - intros [H ->]. exists i. split; [reflexivity|]. apply in_seq. lia.
  - intros [j [E J]]. inversion E; subst. apply in_seq in J. split; auto; lia.
Qed.

Theorem dispatch_exact n target rows :
  accepts n target rows = true <-> Permutation rows (plan n target).
Proof.
  assert (Len : length (plan n target) = n).
  { unfold plan. now rewrite length_map, length_seq. }
  unfold accepts. rewrite !andb_true_iff, Nat.eqb_eq, forallb_forall.
  rewrite unique_exact. split.
  - intros [[L D] R]. apply NoDup_Permutation_bis.
    + exact (NoDup_map_inv _ _ D).
    + rewrite L, Len. reflexivity.
    + intros r H. apply route_exact. auto.
  - intro P. split.
    + split.
      * now rewrite (Permutation_length P).
      * apply (Permutation_NoDup (Permutation_map fst (Permutation_sym P))).
        unfold plan. rewrite map_map. change (NoDup (map (fun i : nat => i) (seq 0 n))).
        rewrite map_id. apply seq_NoDup.
    + intros r H. apply route_exact. exact (Permutation_in r P H).
Qed.

(* File slot 0 on A. Volume slots 1 and 2 on B and C. *)
Definition mixed_target i := nth i [0;1;2] 3.
Example member_order_can_change :
  accepts 3 mixed_target [(2,2);(0,0);(1,1)] = true.
Proof. reflexivity. Qed.
Example same_member_totals_wrong_objects :
  accepts 3 mixed_target [(0,1);(1,0);(2,2)] = false.
Proof. reflexivity. Qed.
Example right_destinations_duplicate_slot :
  accepts 3 mixed_target [(0,0);(1,1);(1,1)] = false.
Proof. reflexivity. Qed.

Print Assumptions dispatch_exact.
