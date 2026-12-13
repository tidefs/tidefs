(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Require Import TargetSearch RefillCut.
Import ListNotations.

(* One funded slot class. Each object has its own eligibility tree and
   nested caps. A leaf admits zero or one part of that object. The same
   disk number refers to one shared physical balance across all trees. *)
Record request := Request { serial : nat; width : nat; policy : tree }.
Definition uses (chosen : list nat) d := count_occ Nat.eq_dec chosen d.
Definition fits_batch batch (capacity : nat -> nat) (plan : request -> list nat) :=
  (forall r, In r batch -> legal 1 (policy r) (plan r) /\ length (plan r) = width r) /\
  (forall d, total batch (fun r => uses (plan r) d) <= capacity d).

Section Certificate.
Variable cut : list nat.

(* Remove the proposed bottleneck from each full tree, not just from the
   candidates the search happened to visit. Keep every domain cap. *)
Fixpoint outside t := match t with
  | Disk d n => Disk d (if existsb (Nat.eqb d) cut then 0 else n)
  | Branch cap l r => Branch cap (outside l) (outside r)
  end.
Definition unavoidable r := width r - slots 1 (outside (policy r)).

Lemma counted d : existsb (Nat.eqb d) cut = true -> 1 <= total cut (uses [d]).
Proof.
  induction cut as [|c rest IH]; simpl; [discriminate|].
  unfold uses in *. simpl. destruct (Nat.eqb_spec d c) as [E|N].
  - subst. destruct (Nat.eq_dec c c); [lia|contradiction].
  - simpl. intro H. eapply Nat.le_trans; [exact (IH H)|apply Nat.le_add_l].
Qed.

Lemma combined a b : total cut (uses (a ++ b)) = total cut (uses a) + total cut (uses b).
Proof.
  unfold uses. induction cut; simpl; [reflexivity|]. rewrite count_occ_app. lia.
Qed.

Lemma crossing t chosen : legal 1 t chosen ->
  length chosen <= slots 1 (outside t) + total cut (uses chosen).
Proof.
  intro H. induction H as [|d n N|cap l r a b L IL R IR C].
  - simpl. lia.
  - cbn [length outside slots]. destruct (existsb (Nat.eqb d) cut) eqn:E.
    + exact (counted d E).
    + rewrite (proj2 (Nat.leb_le _ _) N). lia.
  - rewrite length_app, combined. cbn [outside slots]. lia.
Qed.

(* A bad greedy order or an incomplete flow cannot certify failure. A
   strict deficit on this inequality rules out every legal assignment. *)
Theorem batch_bound batch capacity plan : fits_batch batch capacity plan ->
  total batch unavoidable <= total cut capacity.
Proof.
  intros [P C]. transitivity (total batch (fun r => total cut (uses (plan r)))).
  - apply monotone. intros r I. destruct (P r I) as [L W].
    pose proof (crossing _ _ L). unfold unavoidable. lia.
  - rewrite transpose. apply monotone. intros d _. apply C.
Qed.
End Certificate.

(* Disk 0 is alone at one site; disks 1 and 2 share another. One slot per
   disk. The file may use 2, leaving 0 and 1 for the two-site mirror. *)
Definition roster := Branch 2 (Disk 0 1) (Branch 1 (Disk 1 1) (Disk 2 1)).
Definition file := Request 0 1 roster.
Definition mirror := Request 1 2 roster.
Definition alternate r := pick 1 (fun _ _ => serial r) (policy r) (width r).

Example move_unissued_file : fits_batch [file; mirror] (fun _ => 1) alternate.
Proof.
  split.
  - intros r [E|[E|[]]]; subst; unfold alternate; apply exact_pick; cbv; lia.
  - intros [|[|[|d]]]; cbv; lia.
Qed.

(* If the file must use 0, adding capacity at the other site cannot help. *)
Definition restricted := Request 0 1 (Disk 0 1).
Example unavoidable_site_shortage capacity plan : capacity 0 = 1 ->
  ~ fits_batch [restricted; mirror] capacity plan.
Proof.
  intros E F. pose proof (batch_bound [0] _ _ _ F) as H.
  change (2 <= capacity 0 + 0) in H. lia.
Qed.

Print Assumptions batch_bound.
Print Assumptions move_unissued_file.
Print Assumptions unavoidable_site_shortage.
