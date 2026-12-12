(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia Sorting.Permutation Sorting.Sorted.
Import ListNotations.

(* One verified topology and allocation view. Each eligible physical member
   occurs exactly once with its maximum payable size for a common shard role.
   Branches impose nested upper bounds. An artificial grouping can use the
   request width as its cap. No cross-branch resource or loss constraints. *)
Inductive tree := Disk (id limit : nat) | Branch (cap : nat) (l r : tree).

Section Query.
Variable size : nat.
Inductive legal : tree -> list nat -> Prop :=
  | skip_disk id n : legal (Disk id n) []
  | take_disk id n : size <= n -> legal (Disk id n) [id]
  | join cap l r a b : legal l a -> legal r b -> length a + length b <= cap ->
      legal (Branch cap l r) (a ++ b).

Fixpoint members t := match t with
  | Disk id _ => [id]
  | Branch _ l r => members l ++ members r
  end.
Lemma from_roster t chosen : legal t chosen -> incl chosen (members t).
Proof. intro H. induction H; simpl; [apply incl_nil_l|apply incl_refl|now apply incl_app_app]. Qed.
Theorem distinct_targets t chosen : legal t chosen -> NoDup (members t) -> NoDup chosen.
Proof.
  intro H. induction H as [|id n N|cap l r a b L IL R IR C]; simpl; intro U.
  - constructor.
  - exact U.
  - apply NoDup_app.
    + apply IL. now apply NoDup_app_remove_r in U.
    + apply IR. now apply NoDup_app_remove_l in U.
    + intros x A B. pose proof (from_roster _ _ L x A) as I.
      pose proof (from_roster _ _ R x B) as J.
      apply in_split in I as [prefix [tail E]]. rewrite E, <- app_assoc in U.
      apply NoDup_remove_2 in U. apply U. apply in_or_app. right.
      now apply in_or_app; right.
Qed.

Fixpoint slots t := match t with
  | Disk _ n => if size <=? n then 1 else 0
  | Branch cap l r => Nat.min cap (slots l + slots r)
  end.
Theorem upper_bound t chosen : legal t chosen -> length chosen <= slots t.
Proof.
  intro H. induction H; simpl; [lia|now rewrite (proj2 (Nat.leb_le _ _) H)|].
  rewrite length_app. lia.
Qed.

(* A preference, such as a weighted split, may not use up capacity that the
   other side cannot replace. Clamp it to the full interval of legal splits. *)
Definition split_count want left right prefer :=
  Nat.max (want - right) (Nat.min prefer (Nat.min want left)).
Theorem split_fits want left right prefer : want <= left + right ->
  let a := split_count want left right prefer in
  a <= left /\ want - a <= right /\ a + (want - a) = want.
Proof. unfold split_count. cbn zeta. lia. Qed.
Variable prefer : tree -> nat -> nat.
Fixpoint pick t want := match t with
  | Disk id _ => match want with 0 => [] | _ => [id] end
  | Branch _ l r =>
      let a := split_count want (slots l) (slots r) (prefer t want) in
      pick l a ++ pick r (want - a)
  end.
Theorem exact_pick t want : want <= slots t ->
  legal t (pick t want) /\ length (pick t want) = want.
Proof.
  revert want. induction t as [id n|cap l L r R]; intros want H; simpl in *.
  - destruct (size <=? n) eqn:E; [apply Nat.leb_le in E|];
      destruct want as [|[|m]]; try lia; split; constructor; auto.
  - pose proof (split_fits want (slots l) (slots r) (prefer (Branch cap l r) want)
                  ltac:(lia)) as S. cbn zeta in S.
    destruct S as [A [B C]]. destruct (L _ A) as [P X]. destruct (R _ B) as [Q Y].
    split; [apply join; [exact P|exact Q|lia]|rewrite length_app; lia].
Qed.

(* A bounded descending array of maxima answers every size query, not one
   array per size. The merge must keep ties, including equal-sized disks. *)
Definition hits xs := length (filter (Nat.leb size) xs).
Lemma misses xs : Forall (fun n => n < size) xs -> hits xs = 0.
Proof.
  intro F. unfold hits. induction F; simpl; auto. now rewrite (proj2 (Nat.leb_gt _ _) H).
Qed.
Lemma cut_hits xs cap : StronglySorted ge xs ->
  hits (firstn cap xs) = Nat.min cap (hits xs).
Proof.
  intro T. revert cap. induction T as [|x xs D IH F]; intros [|cap]; simpl; auto.
  unfold hits in *. simpl. destruct (size <=? x) eqn:E.
  - simpl. now rewrite IH.
  - apply Nat.leb_gt in E.
    assert (M : Forall (fun n => n < size) xs).
    { eapply Forall_impl; [|exact F]. unfold ge. intros; lia. }
    pose proof (misses xs M) as B. unfold hits in B. rewrite IH, B. lia.
Qed.
Lemma perm_hits xs ys : Permutation xs ys -> hits xs = hits ys.
Proof.
  intro P. unfold hits. induction P; simpl; auto.
  - destruct (size <=? x); simpl; lia.
  - destruct (size <=? x), (size <=? y); reflexivity.
  - lia.
Qed.

Inductive index : tree -> list nat -> Prop :=
  | single id n : index (Disk id n) [n]
  | merge cap l r a b sorted : index l a -> index r b ->
      Permutation (a ++ b) sorted -> StronglySorted ge sorted ->
      index (Branch cap l r) (firstn cap sorted).
Theorem indexed_count t xs : index t xs -> hits xs = slots t.
Proof.
  intro T. induction T as [id n|cap l r a b sorted L X R Y P D].
  - unfold hits. simpl. destruct (size <=? n); reflexivity.
  - rewrite cut_hits by exact D. rewrite <- (perm_hits _ _ P). simpl.
    unfold hits in *. now rewrite filter_app, length_app, X, Y.
Qed.
Theorem indexed_feasibility t xs want : index t xs ->
  (want <= hits xs <-> exists chosen, legal t chosen /\ length chosen = want).
Proof.
  intro I. rewrite (indexed_count _ _ I). split.
  - intro H. exists (pick t want). now apply exact_pick.
  - intros [chosen [P <-]]. now apply upper_bound.
Qed.
End Query.

(* Three copies across distinct sites. Site A's two large disks contribute
   only one. At size 5 the singleton in site C can no longer participate. *)
Definition sites := Branch 3 (Branch 1 (Disk 1 9) (Disk 2 9))
                             (Branch 3 (Disk 3 6) (Disk 4 4)).
Example weighted_preference_cannot_break_separation :
  pick 4 (fun _ _ => 99) sites 3 = [1;3;4].
Proof. reflexivity. Qed.
Example enough_disks_but_too_few_sites : slots 5 sites = 2.
Proof. reflexivity. Qed.

Print Assumptions distinct_targets.
Print Assumptions upper_bound.
Print Assumptions exact_pick.
Print Assumptions indexed_count.
Print Assumptions indexed_feasibility.
