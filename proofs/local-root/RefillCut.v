(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One unavoidable phase of a frozen publication. Cells describe disjoint
   physical ranges. Rows are distinct obligations that coexist. Allow a row
   to split across cells at byte granularity, ignoring alignment. *)
Record row := Row { id : nat; minimum : nat; allowed : list nat }.
Definition total {A} (xs : list A) (f : A -> nat) :=
  fold_right (fun x n => f x + n) 0 xs.
Lemma monotone {A} (xs : list A) f g :
  (forall x, In x xs -> f x <= g x) -> total xs f <= total xs g.
Proof.
  induction xs as [|x xs IH]; simpl; intro H; [lia|].
  specialize (IH (fun a I => H a (or_intror I))). specialize (H x (or_introl eq_refl)). lia.
Qed.
Lemma transpose {A B} (xs : list A) (ys : list B) (f : A -> B -> nat) :
  total xs (fun x => total ys (f x)) = total ys (fun y => total xs (fun x => f x y)).
Proof.
  induction xs as [|x xs IH].
  - induction ys; simpl in *; lia.
  - simpl. rewrite IH. clear IH. induction ys; simpl in *; lia.
Qed.

Definition forced (inside : nat -> bool) r :=
  if forallb inside (allowed r) then minimum r else 0.
Definition local (inside : nat -> bool) (bytes : nat -> nat) c :=
  if inside c then bytes c else 0.
Definition fits cells rows capacity (pay : row -> nat -> nat) :=
  (forall r, In r rows -> minimum r <= total cells (pay r) /\
    forall c, In c cells -> 0 < pay r c -> In c (allowed r)) /\
  (forall c, In c cells -> total rows (fun r => pay r c) <= capacity c).

Theorem capacity_cut cells rows capacity pay inside :
  fits cells rows capacity pay ->
  total rows (forced inside) <= total cells (local inside capacity).
Proof.
  intros [R C]. transitivity (total rows (fun r => total cells (local inside (pay r)))).
  - apply monotone. intros r I. destruct (R r I) as [L A].
    unfold forced. destruct (forallb inside (allowed r)) eqn:B; [|lia].
    rewrite forallb_forall in B. eapply Nat.le_trans; [exact L|].
    apply monotone. intros c J. unfold local. destruct (inside c) eqn:E; [lia|].
    destruct (Nat.eq_dec (pay r c) 0); [lia|].
    specialize (B c (A c J ltac:(lia))). congruence.
  - rewrite transpose. apply monotone. intros c J. unfold local.
    destruct (inside c); [now apply C|].
    clear R C. induction rows; simpl in *; lia.
Qed.

(* Extra capacity outside the cut cannot pay for the deficit inside. *)
Theorem necessary_relief cells rows capacity extra pay inside :
  fits cells rows (fun c => capacity c + extra c) pay ->
  total rows (forced inside) - total cells (local inside capacity) <=
    total cells (local inside extra).
Proof.
  intro F. pose proof (capacity_cut _ _ _ _ inside F) as H.
  assert (E : total cells (local inside (fun c => capacity c + extra c)) =
    total cells (local inside capacity) + total cells (local inside extra)).
  { clear H F. induction cells as [|c cs IH]; [reflexivity|].
    simpl. rewrite IH. unfold local. destruct (inside c); lia. }
  lia.
Qed.

(* Units of 4 KiB, not a reconstruction of any device. Both initial plans
   charge 8+6 to cell 0 with room for 8. Only one can use cell 1. *)
Definition room c := if c =? 0 then 8 else 6.
Definition fixed := Row 0 8 [0].
Definition pinned := Row 1 6 [0].
Definition movable := Row 1 6 [0;1].
Definition other_cell r c := if id r =? c then minimum r else 0.
Example six_missing pay : ~ fits [0;1] [fixed;pinned] room pay.
Proof.
  intro F. pose proof (capacity_cut _ _ _ _ (Nat.eqb 0) F) as H. cbv in H. lia.
Qed.
Example same_quote_but_space : fits [0;1] [fixed;movable] room other_cell.
Proof.
  split; intros x [E|[E|[]]]; subst; cbv; intuition; subst; cbv in *; intuition lia.
Qed.

Print Assumptions capacity_cut.
Print Assumptions necessary_relief.
