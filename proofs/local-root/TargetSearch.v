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

Module TwoStage.
(* One eligible roster and committed policy. The same choice of targets
   affects two ordered, internally parallel waits. The fixed participants
   in each wait supply a floor even if the chosen targets are fast. *)
Definition peak (cost : nat -> nat) floor xs :=
  fold_right (fun i n => Nat.max (cost i) n) floor xs.
Lemma peak_bound cost floor xs bound : peak cost floor xs <= bound <->
  floor <= bound /\ (forall i, In i xs -> cost i <= bound).
Proof.
  unfold peak. induction xs as [|i xs IH]; cbn [fold_right In].
  - firstorder.
  - rewrite Nat.max_lub_iff, IH. firstorder congruence.
Qed.
Lemma breakpoint cost floor xs : In (peak cost floor xs) (floor :: map cost xs).
Proof.
  unfold peak. induction xs as [|i xs IH]; cbn [fold_right map]; [now left|].
  destruct (Nat.max_dec (cost i) (fold_right (fun j n => Nat.max (cost j) n) floor xs))
    as [E|E]; rewrite E; [now right; left|].
  destruct IH; [now left|now right; right].
Qed.

Section Query.
Variables prepare select : nat -> nat.
Variables size width p0 s0 : nat.
Hypothesis positive : 0 < size.

Definition inside p s i := prepare i <= p /\ select i <= s.
Fixpoint restrict p s t := match t with
  | Disk i n => Disk i (if (prepare i <=? p) && (select i <=? s) then n else 0)
  | Branch cap l r => Branch cap (restrict p s l) (restrict p s r)
  end.
Lemma filtered p s t xs : legal size (restrict p s t) xs <->
  legal size t xs /\ Forall (inside p s) xs.
Proof.
  split.
  - revert xs. induction t as [i n|cap l L r R]; intros xs H; simpl in H; inversion H; subst.
    + split; constructor.
    + destruct ((prepare i <=? p) && (select i <=? s)) eqn:E; [|lia].
      apply andb_true_iff in E. rewrite !Nat.leb_le in E.
      split; [now constructor|constructor; [exact E|constructor]].
    + match goal with A : legal _ (restrict _ _ l) _, B : legal _ (restrict _ _ r) _ |- _ =>
        apply L in A as [LA FA]; apply R in B as [LB FB] end.
      split; [now constructor|now apply Forall_app].
  - intros [H F]. induction H as [|i n N|cap l r a b L IL R IR C]; simpl.
    + constructor.
    + inversion F; subst. constructor. destruct ((prepare i <=? p) && (select i <=? s)) eqn:E;
        [assumption|]. apply andb_false_iff in E. rewrite !Nat.leb_gt in E. unfold inside in *. lia.
    + apply Forall_app in F as [A B]. now constructor; auto.
Qed.

Definition fits t p s := (p0 <=? p) && (s0 <=? s) && (width <=? slots size (restrict p s t)).
Definition holds t xs := legal size t xs /\ length xs = width.
Lemma fit_exact t p s : fits t p s = true <-> exists xs, holds t xs /\
  peak prepare p0 xs <= p /\ peak select s0 xs <= s.
Proof.
  unfold fits, holds. rewrite !andb_true_iff, !Nat.leb_le. split.
  - intros [[P S] W]. destruct (exact_pick size (fun _ _ => 0) _ _ W) as [L N].
    apply filtered in L as [L F]. rewrite Forall_forall in F. unfold inside in F.
    eexists. split; [split; [exact L|exact N]|]. rewrite !peak_bound. firstorder.
  - intros [xs [[L N] [P S]]]. apply peak_bound in P. apply peak_bound in S.
    split; [tauto|]. rewrite <- N. apply upper_bound, filtered. split; [exact L|].
    rewrite Forall_forall. unfold inside. firstorder.
Qed.

(* P grows, S shrinks. When a pair fits, no later P can improve its
   cost with that S. Otherwise no later S can fit with that P. The
   implementation need only retain the best pair, not the whole list. *)
Variable roster : tree.
Fixpoint sweep fuel ps ss : list (nat * nat) :=
  match fuel, ps, ss with
  | S n, p :: pp, s :: st =>
      if fits roster p s then (p,s) :: sweep n ps st else sweep n pp ss
  | _, _, _ => []
  end.
Definition offers budget rows := exists p s, In (p,s) rows /\ p + s <= budget.
Lemma walk n ps ss budget : length ps + length ss <= n ->
  StronglySorted le ps -> StronglySorted ge ss ->
  (offers budget (sweep n ps ss) <-> exists p s,
    In p ps /\ In s ss /\ fits roster p s = true /\ p + s <= budget).
Proof.
  revert ps ss. unfold offers. induction n as [|n IH];
    intros [|p ps] [|s ss] N P S; cbn [length] in N; try lia;
    cbn [sweep In]; try solve [firstorder].
  inversion P as [|? ? PP LP]; subst. inversion S as [|? ? SS GS]; subst.
  rewrite Forall_forall in LP, GS. unfold ge in GS.
  destruct (fits roster p s) eqn:E.
  - specialize (IH (p :: ps) ss ltac:(simpl; lia) P SS). split.
    + intros [x [y [[A|A] B]]].
      * inversion A; subst x y. exists p,s. auto.
      * destruct (proj1 IH (ex_intro _ x (ex_intro _ y (conj A B)))) as [a [b [I [J K]]]].
        exists a,b. simpl in I. auto.
    + intros [x [y [I [[<-|J] [F B]]]]].
      * exists p,s. split; [now left|]. destruct I as [<-|I]; [assumption|].
        specialize (LP x I). lia.
      * assert (A : exists a b, In (a,b) (sweep n (p :: ps) ss) /\ a + b <= budget).
        { apply IH. exists x,y. simpl. auto. }
        destruct A as [a [b [M L]]]. exists a,b. split; [now right|exact L].
  - specialize (IH ps (s :: ss) ltac:(simpl; lia) PP S). rewrite IH. simpl. split.
    + intros [x [y [I K]]]. exists x,y. auto.
    + intros [x [y [[<-|I] [J [F B]]]]]; [|exists x,y; auto].
      assert (D : y <= s) by (destruct J as [<-|J]; [lia|now apply GS]).
      apply fit_exact in F as [xs [H [U V]]].
      assert (C : fits roster p s = true).
      { apply fit_exact. exists xs. split; [exact H|split; [exact U|lia]]. }
      congruence.
Qed.

(* It suffices to include the costs of roster members and both floors.
   Extra thresholds and repeated values are harmless. *)
Lemma covers cost floor xs thresholds : holds roster xs ->
  incl (floor :: map cost (members roster)) thresholds ->
  In (peak cost floor xs) thresholds.
Proof.
  intros [L _] T. apply T. destruct (breakpoint cost floor xs) as [E|I]; [now left|].
  right. apply in_map_iff in I as [i [E I]]. rewrite <- E.
  apply in_map. exact (from_roster _ _ _ L i I).
Qed.

Theorem exact ps ss budget : StronglySorted le ps -> StronglySorted ge ss ->
  incl (p0 :: map prepare (members roster)) ps ->
  incl (s0 :: map select (members roster)) ss ->
  (offers budget (sweep (length ps + length ss) ps ss) <->
   exists xs, holds roster xs /\ peak prepare p0 xs + peak select s0 xs <= budget).
Proof.
  intros P S A B. rewrite walk by auto. split.
  - intros [p [s [_ [_ [F D]]]]]. apply fit_exact in F as [xs [H [U V]]].
    exists xs. split; [assumption|lia].
  - intros [xs [H D]]. exists (peak prepare p0 xs), (peak select s0 xs).
    split; [now apply covers|]. split; [now apply covers|].
    split; [apply fit_exact; exists xs; auto|assumption].
Qed.
End Query.

Print Assumptions fit_exact.
Print Assumptions exact.
End TwoStage.
