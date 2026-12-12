(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Require Import ReclaimRunway.
Import ListNotations.

(* One resource on one member. A verified advance moves to the next
   stage. A cut includes reconciliation through a safe retry of this
   stage, not a second application of an already selected edit. *)
Record stage := Stage { advance : segment; retry : segment }.
Inductive history : list stage -> nat -> list segment -> Prop :=
| done k : history [] k []
| forward s rest k xs : history rest k xs ->
    history (s :: rest) k (advance s :: xs)
| interrupted s rest k xs : history (s :: rest) k xs ->
    history (s :: rest) (S k) (retry s :: xs).

Fixpoint row s (tail : nat -> nat) k :=
  match k with
  | 0 => need (advance s) (tail 0)
  | S j => Nat.max (need (advance s) (tail (S j))) (need (retry s) (row s tail j))
  end.
Definition price steps after := fold_right row (fun _ => after) steps.
Definition cost xs after := need (summarize xs) after.

Lemma cost_cons b xs after : cost (b :: xs) after = need b (cost xs after).
Proof. unfold cost, summarize. cbn [fold_right]. apply ordered_join. Qed.

Lemma need_mono b x y : x <= y -> need b x <= need b y.
Proof. unfold need. lia. Qed.

Lemma covers_history steps k xs after :
  history steps k xs -> cost xs after <= price steps after k.
Proof.
  intro H. induction H.
  - unfold cost, need, summarize, price. simpl. lia.
  - rewrite cost_cons. eapply Nat.le_trans; [apply need_mono; exact IHhistory|].
    destruct k; [apply Nat.le_refl|apply Nat.le_max_l].
  - rewrite cost_cons. eapply Nat.le_trans; [apply need_mono; exact IHhistory|].
    apply Nat.le_max_r.
Qed.

Lemma attaining_history steps after k :
  exists xs, history steps k xs /\ cost xs after = price steps after k.
Proof.
  revert k. induction steps as [|s rest IH].
  - intro k. exists []. split; [constructor|].
    unfold cost, need, summarize, price. simpl. lia.
  - induction k as [|k IHK].
    + destruct (IH 0) as [xs [H E]]. exists (advance s :: xs).
      split; [now constructor|]. now rewrite cost_cons, E.
    + destruct (Nat.max_dec (need (advance s) (price rest after (S k)))
                            (need (retry s) (price (s :: rest) after k))) as [E|E].
      * destruct (IH (S k)) as [xs [H V]]. exists (advance s :: xs).
        split; [now constructor|]. rewrite cost_cons, V. symmetry. exact E.
      * destruct IHK as [xs [H V]]. exists (retry s :: xs).
        split; [now apply interrupted|]. rewrite cost_cons, V. symmetry. exact E.
Qed.

Theorem exact_replay_space steps k after free :
  (forall xs, history steps k xs -> Forall (fun b => debit b <= peak b) xs) ->
  (price steps after k <= free <-> forall xs, history steps k xs -> runs xs free after).
Proof.
  intro Valid. split.
  - intros Fits xs H. apply (proj1 (exact_runway xs free after (Valid xs H))).
    exact (Nat.le_trans _ _ _ (covers_history _ _ _ after H) Fits).
  - intro All. destruct (attaining_history steps after k) as [xs [H E]].
    rewrite <- E. now apply (proj2 (exact_runway xs free after (Valid xs H))), All.
Qed.

(* The forward stages each return their full debit. A failed attempt
   strands three units at the first stage or two at the second. *)
Definition suffix := [Stage (leaf 6 6 6) (leaf 4 3 0); Stage (leaf 8 8 8) (leaf 5 2 0)].
Example repeated_cuts : map (price suffix 0) [0;1;2] = [8;11;14].
Proof. reflexivity. Qed.

Print Assumptions exact_replay_space.
