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

Module ReceiptBatch.
(* One Pool, I/O class and immutable view. Before expanding absent keys
   into target slots, compare both bytes and birth binding. The naturals
   denote exact identities, not checksums or attempt-local indices. *)
Definition binding := (nat * nat)%type.
Definition request := (nat * binding)%type.
Definition same (a b : binding) := (fst a =? fst b) && (snd a =? snd b).
Lemma same_exact a b : same a b = true <-> a = b.
Proof.
  destruct a, b. unfold same. cbn. rewrite andb_true_iff, !Nat.eqb_eq.
  split; [intros [-> ->]|intro E; inversion E]; auto.
Qed.

(* Reference for keyed insertion. A conflict rejects the whole batch. *)
Definition lookup key (work : list request) := find (fun r => fst r =? key) work.
Fixpoint collect (xs : list request) : option (list request) :=
  match xs with
  | [] => Some []
  | (key, b) :: rest =>
    match collect rest with
    | None => None
    | Some work =>
      match lookup key work with
      | None => Some ((key, b) :: work)
      | Some (_, old) => if same b old then Some work else None
      end
    end
  end.

Theorem one_per_key xs work : collect xs = Some work -> NoDup (map fst work).
Proof.
  revert work. induction xs as [|[k b] xs IH]; intros work C; cbn [collect] in C.
  - inversion C. constructor.
  - destruct (collect xs) as [tail|]; [|discriminate].
    specialize (IH tail eq_refl). destruct (lookup k tail) as [[j old]|] eqn:F.
    + destruct (same b old); [congruence|discriminate].
    + inversion C; subst. constructor; [|exact IH].
      intro H. apply in_map_iff in H. destruct H as [r [E I]].
      unfold lookup in F. apply (find_none _ _ F) in I. rewrite E, Nat.eqb_refl in I. discriminate.
Qed.

(* Project the exact current evidence for a key only after checking the
   receipt and placement. Unverified or missing evidence cannot pass. *)
Section Readback.
Variable observed : nat -> option binding.
Definition matches (r : request) :=
  match observed (fst r) with Some b => same (snd r) b | None => false end.
Definition verify xs :=
  match collect xs with Some work => forallb matches work | None => false end.

Lemma check_once xs : verify xs = true <-> forallb matches xs = true.
Proof.
  unfold verify. induction xs as [|[k b] xs IH]; [reflexivity|].
  cbn [collect forallb]. destruct (collect xs) as [work|].
  2: { rewrite andb_true_iff, <- IH. intuition discriminate. }
  destruct (lookup k work) as [[j old]|] eqn:F.
  2: { cbn [forallb]. now rewrite !andb_true_iff, IH. }
  unfold lookup in F. apply find_some in F. destruct F as [I E].
  cbn in E. apply Nat.eqb_eq in E. subst j.
  rewrite andb_true_iff, <- IH. destruct (same b old) eqn:S.
  - apply same_exact in S. subst b. split; [|tauto].
    intro H. split; [now apply (proj1 (forallb_forall _ _) H)|exact H].
  - split; [discriminate|]. intros [H A].
    apply (proj1 (forallb_forall _ _) A) in I. unfold matches in H, I. cbn in H, I.
    destruct (observed k); [|discriminate]. apply same_exact in H, I.
    assert (b = old) as E by congruence. apply same_exact in E. congruence.
Qed.

(* Returning by original position preserves every request, including repeats. *)
Theorem verify_exact xs : verify xs = true <->
  map (fun r => observed (fst r)) xs = map (fun r => Some (snd r)) xs.
Proof.
  rewrite check_once, forallb_forall, map_ext_in_iff.
  assert (M : forall r, matches r = true <-> observed (fst r) = Some (snd r)).
  { intro r. unfold matches. destruct (observed (fst r)).
    - rewrite same_exact. split; congruence.
    - split; discriminate. }
  split; intros H r I; apply M; auto.
Qed.
End Readback.

Example exact_repeat :
  collect [(7,(3,1));(7,(3,1))] = Some [(7,(3,1))].
Proof. reflexivity. Qed.
Example conflicting_birth : collect [(7,(3,1));(7,(3,2))] = None.
Proof. reflexivity. Qed.
Example stale_retry : verify (fun _ => Some (3,1)) [(7,(3,2))] = false.
Proof. reflexivity. Qed.
End ReceiptBatch.

Print Assumptions ReceiptBatch.one_per_key.
Print Assumptions ReceiptBatch.verify_exact.
