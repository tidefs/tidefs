(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia Sorting.Permutation.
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

Local Lemma scale_total {A} (xs : list A) (f : A -> nat) k :
  total xs (fun x => f x * k) = total xs f * k.
Proof. induction xs; simpl; [reflexivity|rewrite IHxs, Nat.mul_add_distr_r; reflexivity]. Qed.

(* A chunk and a map page need not have the same size. Deduct fixed
   charges from each balance first. The price is a lower bound per copy
   of this request, not the average size of the batch. *)
Theorem priced_bound batch (price : request -> nat) capacity plan :
  (forall r, In r batch -> legal 1 (policy r) (plan r) /\ length (plan r) = width r) ->
  (forall d, total batch (fun r => uses (plan r) d * price r) <= capacity d) ->
  total batch (fun r => unavoidable r * price r) <= total cut capacity.
Proof.
  intros P C. transitivity (total batch
    (fun r => total cut (fun d => uses (plan r) d * price r))).
  - apply monotone. intros r I. destruct (P r I) as [L W].
    rewrite scale_total. apply Nat.mul_le_mono_r.
    pose proof (crossing _ _ L). unfold unavoidable. lia.
  - rewrite transpose. apply monotone. intros d _. apply C.
Qed.

(* A bad greedy order or an incomplete flow cannot certify failure. A
   strict deficit on this inequality rules out every legal assignment. *)
Theorem batch_bound batch capacity plan : fits_batch batch capacity plan ->
  total batch unavoidable <= total cut capacity.
Proof.
  intros [P C]. pose proof (priced_bound batch (fun _ => 1) capacity plan P) as H.
  cbv beta in H. rewrite scale_total, Nat.mul_1_r in H. apply H.
  intro d. rewrite scale_total, Nat.mul_1_r. exact (C d).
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

Print Assumptions priced_bound.
Print Assumptions batch_bound.
Print Assumptions move_unissued_file.
Print Assumptions unavoidable_site_shortage.

Module MixedSpace.
(* One row per distinct domain, with identical eligibility and equal
   funded slots. Each pair needs two different rows. At the first row,
   place x first copies and y singletons. The x missing copies are now
   ordinary singletons on the remaining rows. Each can use any of them. *)
Fixpoint feasible (rows : list nat) (singles pairs : nat) : Prop :=
  match rows with
  | [] => singles = 0 /\ pairs = 0
  | c :: tail => exists x y,
      x <= pairs /\ y <= singles /\ x + y <= c /\
      feasible tail (singles - y + x) (pairs - x)
  end.

Definition space := fold_right Nat.add 0.
Definition largest := fold_right Nat.max 0.

Lemma largest_bound rows : largest rows <= space rows.
Proof.
  unfold largest, space. induction rows; cbn [fold_right]; lia.
Qed.

(* Each pair consumes at least one slot outside the largest row. Both
   bounds suffice: start a pair before placing a singleton at each row. *)
Theorem joint_limit rows singles pairs :
  feasible rows singles pairs <->
  singles + 2 * pairs <= space rows /\ pairs + largest rows <= space rows.
Proof.
  unfold space, largest. revert singles pairs.
  induction rows as [|c tail IH]; intros singles pairs; cbn [feasible fold_right].
  - lia.
  - split.
    + intros (x & y & X & Y & C & rest). apply IH in rest. lia.
    + intros [room outside].
      exists (Nat.min pairs c), (Nat.min singles (c - pairs)).
      repeat split; try lia. apply IH.
      pose proof (largest_bound tail) as B. unfold largest, space in B. lia.
Qed.

(* Report only representable credit. Sum before clamping: losing high
   bits before subtracting the largest row could hide the other members.
   This is a byte relaxation, not a plan for indivisible records. *)
Theorem mirror_credit rows ceiling pairs :
  pairs <= Nat.min ceiling (Nat.min (space rows / 2) (space rows - largest rows)) <->
  pairs <= ceiling /\ feasible rows 0 pairs.
Proof.
  rewrite joint_limit.
  pose proof (largest_bound rows).
  pose proof (Nat.div_mod (space rows) 2 ltac:(lia)).
  pose proof (Nat.mod_upper_bound (space rows) 2 ltac:(lia)).
  lia.
Qed.
Print Assumptions mirror_credit.

Example not_additive :
  feasible [8; 1; 1] 10 0 /\ feasible [8; 1; 1] 0 2 /\
  ~ feasible [8; 1; 1] 0 3 /\ ~ feasible [8; 1; 1] 7 2 /\
  feasible [8; 1; 1] 6 2.
Proof. repeat rewrite joint_limit. cbv. lia. Qed.

(* Consume s singles and m pairs from an already feasible set. The caller
   checks distinct targets and disjoint debits. A proposed batch must leave
   a solution for the other requests, not just fit its chosen disks. *)
Theorem debit_limit before after singles pairs s m :
  feasible before (s + singles) (m + pairs) ->
  space before = space after + s + 2 * m ->
  (feasible after singles pairs <->
   s + m + (m + pairs) + largest after <= space before).
Proof. repeat rewrite joint_limit. lia. Qed.

(* For a run on fixed targets, list the chosen rows first, with their
   residuals a and b. Only the largest untouched row can limit the run:
   each chosen balance falls by exactly n. *)
Theorem single_run n a rest singles pairs :
  feasible (n + a :: rest) (n + singles) pairs ->
  (feasible (a :: rest) singles pairs <->
   n + pairs + largest rest <= space (n + a :: rest)).
Proof.
  repeat rewrite joint_limit. unfold largest, space. cbn [fold_right]. lia.
Qed.

Theorem mirror_run n a b rest singles pairs :
  feasible (n + a :: n + b :: rest) singles (n + pairs) ->
  (feasible (a :: b :: rest) singles pairs <->
   n + (n + pairs) + largest rest <= space (n + a :: n + b :: rest)).
Proof.
  repeat rewrite joint_limit. unfold largest, space. cbn [fold_right]. lia.
Qed.

(* One row can cover every other row combined. Spending n on it and
   any one other row preserves every feasible suffix, even if n > 1.
   Skipping it would spend twice as much outside that row. *)
Theorem dominant_mirror n a b rest singles pairs :
  n + b + space rest <= n + a ->
  feasible (n + a :: n + b :: rest) singles (n + pairs) ->
  feasible (a :: b :: rest) singles pairs.
Proof.
  pose proof (largest_bound rest).
  repeat rewrite joint_limit. unfold largest, space in *. cbn [fold_right]. lia.
Qed.
Print Assumptions dominant_mirror.

(* Split at most this many unrestricted choices among workers, not this
   many per worker. They still need distinct slots and request rights. *)
Theorem independent_choices before after singles pairs s m :
  feasible before (s + singles) (m + pairs) ->
  space before = space after + s + 2 * m ->
  largest after <= largest before ->
  s + m <= space before - (m + pairs) - largest before ->
  feasible after singles pairs.
Proof. repeat rewrite joint_limit. lia. Qed.

(* B for one single and C,D for one pair are individually safe, on
   disjoint disks. Together they leave the last pair only A. Move the
   single to A instead and that pair can still use A,B. *)
Example stale_choices :
  feasible [3; 1; 1; 1] 1 2 /\
  feasible [3; 0; 1; 1] 0 2 /\ feasible [3; 1; 0; 0] 1 1 /\
  ~ feasible [3; 0; 0; 0] 0 1 /\ feasible [2; 1; 0; 0] 0 1.
Proof. repeat rewrite joint_limit. cbv. lia. Qed.

Print Assumptions joint_limit.
Print Assumptions debit_limit.
Print Assumptions single_run.
Print Assumptions mirror_run.
Print Assumptions independent_choices.
End MixedSpace.

Module MirrorUpgrade.
Import MixedSpace.

(* One row per domain: (available slots, fixed first copies needing a
   second copy elsewhere). Exclude the fixed copies from free slots.
   Rows can be reordered, never split into independent domains. *)
Definition slots_left (xs : list (nat * nat)) := space (map fst xs).
Definition fixed_left (xs : list (nat * nat)) := space (map snd xs).
Definition pressure (xs : list (nat * nat)) :=
  largest (map (fun p => fst p + snd p) xs).

(* Allocate each missing replica on a different row. After those choices
   the remaining flexible claims must still have a joint solution. *)
Inductive payable (s m : nat) : list (nat * nat) -> Prop :=
| movable xs : fixed_left xs = 0 -> feasible (map fst xs) s m -> payable s m xs
| mate c a d b xs : payable s m ((c,a) :: (d,b) :: xs) ->
    payable s m ((c,S a) :: (S d,b) :: xs)
| reorder xs ys : Permutation xs ys -> payable s m xs -> payable s m ys.

Lemma totals xs ys : Permutation xs ys ->
  slots_left xs = slots_left ys /\ fixed_left xs = fixed_left ys /\
  pressure xs = pressure ys.
Proof.
  intro P. induction P; unfold slots_left, fixed_left, pressure, space, largest in *;
    cbn [fold_right map fst snd] in *; lia.
Qed.

Lemma limits xs : pressure xs <= slots_left xs + fixed_left xs /\
  (fixed_left xs = 0 -> pressure xs = largest (map fst xs)).
Proof.
  induction xs as [|[c a] xs IH];
    unfold slots_left, fixed_left, pressure, space, largest in *;
    cbn [fold_right map fst snd] in *; lia.
Qed.

Lemma positive (f : nat * nat -> nat) xs : 0 < space (map f xs) ->
  exists p rest, Permutation xs (p :: rest) /\ 0 < f p.
Proof.
  induction xs as [|p xs IH]; unfold space in *; cbn [fold_right map] in *; intro H; [lia|].
  destruct (lt_dec 0 (f p)) as [Y|N].
  - exists p, xs. split; [apply Permutation_refl|assumption].
  - destruct (IH ltac:(lia)) as (q & rest & P & F).
    exists q, (p :: rest). split; [|exact F].
    eapply Permutation_trans; [apply perm_skip; exact P|apply perm_swap].
Qed.

Lemma busy xs t : 0 < t -> t <= pressure xs ->
  exists c a rest, Permutation xs ((c,a) :: rest) /\ t <= c+a.
Proof.
  induction xs as [|[c a] xs IH]; unfold pressure, largest in *;
    cbn [map fold_right fst snd] in *;
    intros H B; [lia|].
  destruct (le_dec t (c+a)) as [Y|N].
  - exists c, a, xs. split; [apply Permutation_refl|assumption].
  - destruct (IH H ltac:(lia)) as (d & b & rest & P & F).
    exists d, b, ((c,a) :: rest). split; [|exact F].
    eapply Permutation_trans; [apply perm_skip; exact P|apply perm_swap].
Qed.

(* A row at the outside limit must participate. Apart from the first
   copy's own row, at most one row can be tight and it has a free slot. *)
Lemma partner s m c a xs :
  s + 2*m + S a + fixed_left xs <= c + slots_left xs ->
  m + Nat.max (c + S a) (pressure xs) <= c + slots_left xs ->
  exists d b rest, Permutation xs ((S d,b) :: rest) /\
    m + pressure rest < c + slots_left xs.
Proof.
  intros A B. destruct (lt_dec (m + pressure xs) (c + slots_left xs)).
  - destruct (positive fst xs ltac:(change (0 < slots_left xs); lia))
      as ([d b] & rest & P & F). cbn in F. destruct d; [lia|].
    exists d, b, rest. split; [exact P|]. pose proof (totals _ _ P) as [_ [_ R]].
    unfold pressure, largest in *; cbn [map fold_right fst snd] in *. lia.
  - destruct (busy xs (c + slots_left xs - m) ltac:(lia) ltac:(lia))
      as (d & b & rest & P & F).
    pose proof (totals _ _ P) as [U [V _]]. pose proof (limits rest) as [W _].
    unfold slots_left, fixed_left, pressure, space, largest in *;
    cbn [fold_right map fst snd] in *.
    destruct d; [lia|]. exists d, b, rest. split; [exact P|lia].
Qed.

Theorem exact s m xs : payable s m xs <->
  s + 2*m + fixed_left xs <= slots_left xs /\ m + pressure xs <= slots_left xs.
Proof.
  split.
  - intro P. induction P as [xs Z F|c a d b xs P IH|xs ys R P IH].
    + rewrite (proj2 (limits xs) Z), Z, Nat.add_0_r. now apply joint_limit.
    + unfold slots_left, fixed_left, pressure, space, largest in *;
        cbn [fold_right map fst snd] in *; lia.
    + destruct (totals _ _ R) as [U [V W]]. now rewrite <- U, <- V, <- W.
  - remember (fixed_left xs) as n eqn:N. revert xs N.
    induction n as [|n IH]; intros xs N [A B].
    + apply movable; [lia|]. rewrite (proj2 (limits xs) (eq_sym N)) in B.
      apply joint_limit. unfold slots_left in *. lia.
    + destruct (positive snd xs ltac:(change (0 < fixed_left xs); lia))
        as ([c a] & tail & P & F). cbn in F. destruct a; [lia|].
      pose proof (totals _ _ P) as [U [V W]].
      rewrite U in A,B. rewrite V in N. rewrite W in B.
      unfold slots_left, fixed_left, pressure, space, largest in A,B,N;
      cbn [fold_right map fst snd] in A,B,N.
      destruct (partner s m c a tail ltac:(unfold fixed_left, slots_left, space; lia) B)
        as (d & b & rest & Q & T).
      eapply reorder.
      * apply Permutation_sym. eapply Permutation_trans; [exact P|now apply perm_skip, Q].
      * pose proof (totals _ _ Q) as [R [V' D]]. apply mate. apply IH;
          unfold slots_left, fixed_left, pressure, space, largest in *;
          cbn [fold_right map fst snd] in *; lia.
Qed.

(* Upgrade k unassigned single-copy grants without changing slot prices. *)
Theorem headroom s m xs k : k <= s -> payable s m xs ->
  (payable (s-k) (m+k) xs <->
   k <= Nat.min (slots_left xs - (s + 2*m + fixed_left xs))
                (slots_left xs - (m + pressure xs))).
Proof. repeat rewrite exact. lia. Qed.

(* Complete n mirrors whose first copies are on one domain. Only the
   largest pressure on an untouched domain can shorten the run. *)
Theorem mate_run s m n c a d b rest :
  payable s m ((c,n+a) :: (n+d,b) :: rest) ->
  (payable s m ((c,a) :: (d,b) :: rest) <->
   n + m + pressure rest <= slots_left ((c,n+a) :: (n+d,b) :: rest)).
Proof.
  repeat rewrite exact. unfold slots_left, fixed_left, pressure, space, largest.
  cbn [fold_right map fst snd]. lia.
Qed.

Example same_free_space :
  ~ payable 1 1 [(4,3);(2,0);(1,0)] /\ payable 1 1 [(4,2);(2,1);(1,0)].
Proof. repeat rewrite exact. cbv. lia. Qed.

Print Assumptions exact.
Print Assumptions headroom.
Print Assumptions mate_run.
End MirrorUpgrade.

Module Uniform.
(* n objects of one width under the same nested limits. The disk test is
   per object; free counts the funded slots available across all objects. *)
Section Batch.
Variable n : nat.
Variable free : nat -> nat.
Fixpoint supply t := match t with
  | Disk d limit => if 1 <=? limit then Nat.min n (free d) else 0
  | Branch cap l r => Nat.min (cap * n) (supply l + supply r)
  end.
Definition jobs t w := map (fun i => Request i w t) (seq 0 n).

(* A saturated branch contributes its per-object cap. A scarce disk
   contributes its entire balance and joins the bottleneck certificate. *)
Lemma shrink t a b : incl a b ->
  slots 1 (outside b t) <= slots 1 (outside a t).
Proof.
  intro I. induction t as [d lim|c l L r R]; cbn [slots outside]; [|lia].
  destruct (existsb (Nat.eqb d) b) eqn:B; [simpl; lia|].
  destruct (existsb (Nat.eqb d) a) eqn:A; [|lia].
  apply existsb_exists in A as [x [X E]].
  assert (existsb (Nat.eqb d) b = true) by (apply existsb_exists; exists x; auto).
  congruence.
Qed.
Lemma cut_cost a b : total (a ++ b) free = total a free + total b free.
Proof. induction a; simpl; lia. Qed.
Lemma certificate t : exists cut,
  slots 1 (outside cut t) * n + total cut free <= supply t.
Proof.
  induction t as [d lim|c l [a A] r [b B]].
  - destruct lim as [|lim].
    + exists []. cbn. lia.
    + destruct (le_dec n (free d)).
      * exists []. cbn. lia.
      * exists [d]. cbn [total fold_right outside slots supply existsb].
        rewrite Nat.eqb_refl. cbn. lia.
  - destruct (le_dec (c*n) (supply l + supply r)) as [S|S].
    + exists []. cbn [slots outside total fold_right supply]. nia.
    + exists (a ++ b). rewrite cut_cost. cbn [slots outside supply].
      pose proof (shrink l a (a ++ b) (incl_appl _ (incl_refl _))) as U.
      pose proof (shrink r b (a ++ b) (incl_appr _ (incl_refl _))) as V. nia.
Qed.
Theorem necessary t w plan : fits_batch (jobs t w) free plan -> w * n <= supply t.
Proof.
  intro F. destruct (certificate t) as [cut C].
  pose proof (batch_bound cut _ _ _ F) as H.
  assert (E : forall xs, total (map (fun i => Request i w t) xs) (unavoidable cut) =
                        (w - slots 1 (outside cut t)) * length xs).
  { unfold total, unavoidable. induction xs; cbn [fold_right length map policy width]; nia. }
  unfold jobs in H. rewrite E, length_seq in H. nia.
Qed.

(* Object i gets a turn each time the quotient (offset + i) / n
   advances. Child intervals partition the parent's turns without a reset. *)
Hypothesis positive : n <> 0.
Definition turns a k i := (a + k + i) / n - (a + i) / n.
Lemma grows a b i : a <= b -> (a + i) / n <= (b + i) / n.
Proof. intro H. apply Nat.Div0.div_le_mono; lia. Qed.
Lemma adjacent a k m i : turns a (k+m) i = turns a k i + turns (a+k) m i.
Proof.
  unfold turns. rewrite Nat.add_assoc.
  pose proof (grows a (a+k) i ltac:(lia)).
  pose proof (grows (a+k) (a+k+m) i ltac:(lia)). lia.
Qed.
Lemma cap_bound a k c i : k <= c*n -> turns a k i <= c.
Proof.
  intro H. unfold turns. pose proof (grows (a+k) (a+c*n) i ltac:(lia)) as D.
  replace (a+c*n+i) with (a+i+c*n) in D by lia. rewrite Nat.div_add in D by assumption. lia.
Qed.
(* Moving the interval boundary by one slot adds exactly one turn
   across all n offsets. Subtract the prefix at the starting boundary. *)
Lemma prefixes a : total (seq 0 n) (fun i => (a+i)/n) = a.
Proof.
  induction a as [|a IH].
  - assert (Z : forall xs, (forall i, In i xs -> i < n) -> total xs (fun i => (0+i)/n) = 0).
    { induction xs as [|i xs J]; intro H; [reflexivity|].
      cbn [total fold_right]. rewrite Nat.div_small by (apply H; now left).
      apply J. intros x I. apply H. now right. }
    apply Z. intros i I. apply in_seq in I. lia.
  - assert (E : forall m b, total (seq b m) (fun i => (S a+i)/n) + (a+b)/n =
                 total (seq b m) (fun i => (a+i)/n) + (a+(b+m))/n).
    { induction m as [|m J]; intro b; cbn [seq total fold_right].
      - now rewrite Nat.add_0_r.
      - specialize (J (S b)). replace (S a+b) with (a+S b) by lia.
        replace (b+S m) with (S b+m) by lia. unfold total in J. lia. }
    specialize (E n 0). rewrite IH in E.
    replace (a+(0+n)) with (a+1*n) in E by lia. rewrite Nat.div_add in E by assumption.
    rewrite Nat.add_0_r in E. lia.
Qed.
Lemma turn_total a k : total (seq 0 n) (turns a k) = k.
Proof.
  assert (E : forall xs, total xs (turns a k) + total xs (fun i => (a+i)/n) =
                        total xs (fun i => (a+k+i)/n)).
  { induction xs as [|i xs IH]; [reflexivity|]. cbn [total fold_right].
    unfold total in IH. unfold turns in *. pose proof (grows a (a+k) i ltac:(lia)). lia. }
  specialize (E (seq 0 n)). rewrite !prefixes in E. lia.
Qed.

Variable prefer : tree -> nat -> nat.
Fixpoint assign t a k i := match t with
  | Disk d _ => repeat d (turns a k i)
  | Branch _ l r =>
      let x := split_count k (supply l) (supply r) (prefer t k) in
      assign l a x i ++ assign r (a+x) (k-x) i
  end.
Lemma per_object t a k i : k <= supply t ->
  legal 1 t (assign t a k i) /\ length (assign t a k i) = turns a k i.
Proof.
  revert a k. induction t as [d lim|c l L r R]; intros a k K; cbn [supply] in K;
    cbn [assign].
  - rewrite repeat_length. split; [|reflexivity].
    destruct (1 <=? lim) eqn:E.
    + apply Nat.leb_le in E. pose proof (cap_bound a k 1 i ltac:(lia)).
      destruct (turns a k i) as [|[|m]]; [constructor|constructor; exact E|lia].
    + pose proof (cap_bound a k 0 i ltac:(lia)).
      replace (turns a k i) with 0 by lia. constructor.
  - pose proof (split_fits k (supply l) (supply r) (prefer (Branch c l r) k) ltac:(lia)) as S.
    cbn zeta in S. destruct S as [X [Y E]].
    set (x := split_count k (supply l) (supply r) (prefer (Branch c l r) k)) in *.
    destruct (L a _ X) as [LL EL]. destruct (R (a+x) _ Y) as [LR ER].
    pose proof (cap_bound a k c i ltac:(lia)).
    split; [apply join; [exact LL|exact LR|]|rewrite length_app];
      rewrite EL, ER, <- adjacent, E; lia.
Qed.
Lemma combined_load (l r : nat -> list nat) d :
  total (seq 0 n) (fun i => uses (l i ++ r i) d) =
  total (seq 0 n) (fun i => uses (l i) d) + total (seq 0 n) (fun i => uses (r i) d).
Proof.
  unfold total, uses. induction (seq 0 n); cbn [fold_right]; [lia|rewrite count_occ_app; lia].
Qed.
(* Count occurrences so the final proof explicitly requires a unique
   roster. Two leaves naming one disk cannot supply two balances. *)
Lemma per_disk t a k d : k <= supply t ->
  total (seq 0 n) (fun i => uses (assign t a k i) d) <= uses (members t) d * free d.
Proof.
  revert a k. induction t as [x lim|c l L r R]; intros a k K; cbn [supply] in K;
    cbn [assign members].
  - unfold uses. cbn [count_occ]. destruct (Nat.eq_dec x d) as [->|N].
    + transitivity (total (seq 0 n) (turns a k)).
      * apply monotone. intros i _. rewrite count_occ_repeat_eq by reflexivity. lia.
      * rewrite turn_total. destruct (1 <=? lim); lia.
    + induction (seq 0 n); cbn [total fold_right]; [lia|].
      rewrite count_occ_repeat_neq by congruence. now apply IHl.
  - pose proof (split_fits k (supply l) (supply r) (prefer (Branch c l r) k) ltac:(lia)) as S.
    cbn zeta in S. destruct S as [X [Y E]].
    rewrite combined_load. unfold uses at 3. rewrite count_occ_app, Nat.mul_add_distr_r.
    apply Nat.add_le_mono; [apply L|apply R]; assumption.
Qed.
Definition plan t w r := assign t 0 (w*n) (serial r).
Theorem construct t w : NoDup (members t) -> w * n <= supply t ->
  fits_batch (jobs t w) free (plan t w).
Proof.
  intros U H. unfold jobs, plan. split.
  - intros r I. apply in_map_iff in I as [i [<- _]]. cbn [serial policy width].
    destruct (per_object t 0 _ i H) as [L E]. split; [exact L|].
    rewrite E. unfold turns. cbn [Nat.add]. rewrite Nat.div_add_l by assumption. lia.
  - intro d. pose proof (per_disk t 0 _ d H) as A.
    pose proof (proj1 (NoDup_count_occ Nat.eq_dec _) U d) as B.
    transitivity (total (seq 0 n) (fun i => uses (assign t 0 (w*n) i) d)).
    + apply Nat.eq_le_incl. clear A. unfold total.
      induction (seq 0 n); cbn [map fold_right serial]; congruence.
    + unfold uses in *. nia.
Qed.
End Batch.

(* The first two disks occupy one node when its cap is 1. Giving them
   independent nodes lets two three-copy objects fit on the same disks. *)
Definition sites node := Branch 3
  (Branch 2 (Branch node (Disk 0 1) (Disk 1 1)) (Disk 2 1))
  (Branch 2 (Disk 3 1) (Disk 4 1)).
Definition balances d := nth d [2; 2; 0; 1; 1] 0.
Example shared_node : supply 2 balances (sites 1) = 4 /\
                      supply 2 balances (sites 2) = 6.
Proof. split; reflexivity. Qed.

Print Assumptions necessary.
Print Assumptions construct.
End Uniform.

Module Grouped.
Import Uniform.

(* Stable class identity plus serial within that class names a unit.
   Different classes debit one shared balance for each physical disk. *)
Record class := Class { tag : nat; units : nat; shape : tree; copies : nat }.
Definition work g := jobs (units g) (shape g) (copies g).
Definition load g (p : request -> list nat) d := total (work g) (fun r => uses (p r) d).
Definition valid g (p : request -> list nat) :=
  forall r, In r (work g) -> legal 1 (policy r) (p r) /\ length (p r) = width r.

(* A class is charged exactly its width times its size. Check its tree
   against these counts alone, not against all unspent Pool slots. *)
Definition counts g q :=
  (forall d, ~ In d (members (shape g)) -> q d = 0) /\
  total (members (shape g)) q = copies g * units g /\
  copies g * units g <= supply (units g) q (shape g).

Lemma sum_uses ds chosen : NoDup ds -> incl chosen ds ->
  total ds (uses chosen) = length chosen.
Proof.
  intro U. induction chosen as [|d rest IH]; intro I.
  - clear I U. induction ds; simpl; auto.
  - apply incl_cons_inv in I as [D R].
    change (total ds (uses ([d] ++ rest)) = S (length rest)).
    rewrite combined, (IH R).
    assert (E : total ds (uses [d]) = uses ds d).
    { clear U D R IH. unfold uses, total. induction ds as [|x xs H]; [reflexivity|].
      cbn [fold_right count_occ] in *. destruct (Nat.eq_dec d x), (Nat.eq_dec x d);
        try congruence; lia. }
    rewrite E. unfold uses. rewrite (proj1 (NoDup_count_occ' Nat.eq_dec ds) U d D). lia.
Qed.

Lemma collapse g p : NoDup (members (shape g)) -> valid g p -> counts g (load g p).
Proof.
  intros U V. split.
  - intros d D. unfold load. apply Nat.le_antisymm; [|lia].
    assert (Z : forall r, In r (work g) -> uses (p r) d = 0).
    { intros r I. apply count_occ_not_In. intro P. apply D.
      pose proof (from_roster _ _ _ (proj1 (V r I)) d P) as H.
      apply in_map_iff in I as [i [E _]]. now subst r. }
    clear V. induction (work g) as [|r rest IH]; [reflexivity|].
    specialize (IH (fun x I => Z x (or_intror I))). unfold total in *. cbn [fold_right].
    rewrite (Z r (or_introl eq_refl)). exact IH.
  - split.
    + unfold load. rewrite <- (transpose (work g) (members (shape g)) (fun r => uses (p r))).
      assert (E : forall r, In r (work g) -> total (members (shape g)) (uses (p r)) = copies g).
      { intros r I. destruct (V r I) as [L W]. apply in_map_iff in I as [i [<- _]].
        rewrite sum_uses, W; [reflexivity|exact U|exact (from_roster _ _ _ L)]. }
      assert (T : total (work g) (fun r => total (members (shape g)) (uses (p r))) =
                  copies g * length (work g)).
      { clear V. induction (work g) as [|r rest IH]; [simpl; lia|].
        specialize (IH (fun x I => E x (or_intror I))).
        unfold total in *. cbn [fold_right length]. rewrite (E r (or_introl eq_refl)). nia. }
      rewrite T. unfold work, jobs. now rewrite length_map, length_seq.
    + apply (necessary _ _ _ _ p). split; [exact V|intro; reflexivity].
Qed.

(* No spare count can move to another disk when the two totals agree. *)
Lemma tight_sum (ds : list nat) f g d : (forall x, f x <= g x) -> total ds f = total ds g ->
  In d ds -> f d = g d.
Proof.
  intros B E D. apply in_split in D as [a [b ->]].
  rewrite !cut_cost in E. pose proof (monotone a f g (fun x _ => B x)).
  pose proof (monotone b f g (fun x _ => B x)). specialize (B d).
  unfold total in *. cbn [fold_right] in E. lia.
Qed.

Definition expand g q := plan (units g) q (fun _ _ => 0) (shape g) (copies g).
Theorem realize g q : units g <> 0 -> NoDup (members (shape g)) -> counts g q ->
  valid g (expand g q) /\ forall d, load g (expand g q) d = q d.
Proof.
  intros N U [Z [T C]].
  destruct (construct _ _ N (fun _ _ => 0) _ _ U C) as [V B].
  split; [exact V|]. intro d. destruct (in_dec Nat.eq_dec d (members (shape g))) as [I|I].
  - destruct (collapse g (expand g q) U V) as [_ [A _]].
    apply (tight_sum (members (shape g))); [exact B|now rewrite T|exact I].
  - rewrite (Z d I). exact (proj1 (collapse g _ U V) d I).
Qed.

Section Pool.
Variable groups : list class.
Variable free : nat -> nat.
Hypothesis roster : forall g, In g groups -> units g <> 0 /\ NoDup (members (shape g)).
Definition funded (q : class -> nat -> nat) :=
  forall d, total groups (fun g => q g d) <= free d.

Theorem exact :
  (exists p, (forall g, In g groups -> valid g (p g)) /\ funded (fun g => load g (p g))) <->
  (exists q, (forall g, In g groups -> counts g (q g)) /\ funded q).
Proof.
  split.
  - intros [p [V F]]. exists (fun g => load g (p g)). split; [|exact F].
    intros g I. exact (collapse _ _ (proj2 (roster g I)) (V g I)).
  - intros [q [C F]]. exists (fun g => expand g (q g)).
    assert (R : forall g, In g groups -> valid g (expand g (q g)) /\
      forall d, load g (expand g (q g)) d = q g d).
    { intros g I. destruct (roster g I) as [N U]. exact (realize _ _ N U (C g I)). }
    split; [intros g I; exact (proj1 (R g I))|].
    intro d. eapply Nat.le_trans; [|exact (F d)]. apply monotone.
    intros g I. rewrite (proj2 (R g I) d). reflexivity.
Qed.
End Pool.
Print Assumptions realize.
Print Assumptions exact.
End Grouped.

Module CapacityProfile.
Import Uniform.

(* The minimum over 0..k, inclusive. *)
Fixpoint least k (f : nat -> nat) :=
  match k with 0 => f 0 | S i => Nat.min (f (S i)) (least i f) end.
Lemma lower k f i : i <= k -> least k f <= f i.
Proof.
  induction k; intro H; [replace i with 0 by lia; reflexivity|].
  cbn [least]. destruct (Nat.eq_dec i (S k)); [subst; apply Nat.le_min_l|].
  specialize (IHk ltac:(lia)). lia.
Qed.
Lemma attains k f : exists i, i <= k /\ least k f = f i.
Proof.
  induction k; [exists 0; auto|]. cbn [least].
  destruct IHk as [i [I E]]. destruct (le_dec (f (S k)) (least k f)).
  - exists (S k). lia.
  - exists i. lia.
Qed.

Section View.
Variable free : nat -> nat.
(* For fixed balances, bound supply for n objects by k*n plus a constant.
   Store just the constant for each k below the largest supported width.
   Compute children once; this recursion specifies values, not work. *)
Fixpoint cost t k : nat :=
  match t with
  | Disk d limit => if (1 <=? limit) && (k =? 0) then free d else 0
  | Branch cap l r => if cap <=? k then 0 else
      least k (fun i => cost l i + cost r (k-i))
  end.

Lemma bound n t k : supply n free t <= k*n + cost t k.
Proof.
  revert k. induction t as [d lim|c l L r R]; intro k; cbn [supply cost].
  - destruct (1 <=? lim); destruct k; cbn; lia.
  - destruct (c <=? k) eqn:E.
    + apply Nat.leb_le in E. nia.
    + destruct (attains k (fun i => cost l i + cost r (k-i))) as [i [I A]].
      rewrite A. specialize (L i). specialize (R (k-i)).
      rewrite Nat.mul_sub_distr_r in R. nia.
Qed.

Lemma tight n t : exists k, k*n + cost t k <= supply n free t.
Proof.
  induction t as [d lim|c l [i L] r [j R]]; cbn [supply cost].
  - destruct (1 <=? lim).
    + destruct (le_dec n (free d)); [exists 1|exists 0]; cbn; lia.
    + exists 0. reflexivity.
  - destruct (le_dec (c*n) (supply n free l + supply n free r)).
    + exists c. rewrite Nat.leb_refl. lia.
    + exists (i+j). destruct (c <=? i+j) eqn:E; rewrite Nat.mul_add_distr_r.
      * lia.
      * pose proof (lower (i+j) (fun x => cost l x + cost r (i+j-x)) i ltac:(lia)) as B.
        cbv beta in B. replace (i+j-i) with j in B by lia. lia.
Qed.

(* A term with k >= w cannot rule out a width-w batch. *)
Theorem truncated n t w need : need <= w*n ->
  (need <= supply n free t <-> forall k, k < w -> need <= k*n + cost t k).
Proof.
  intro W. split.
  - intros H k _. exact (Nat.le_trans _ _ _ H (bound n t k)).
  - intro H. destruct (tight n t) as [k B].
    destruct (lt_dec k w) as [K|K]; [specialize (H k K); lia|nia].
Qed.

Definition ceiling t w := least (w-1) (fun k => cost t k / (w-k)).
Theorem capacity n t w : 0 < w -> (n <= ceiling t w <-> w*n <= supply n free t).
Proof.
  intro W. unfold ceiling. rewrite (truncated n t w (w*n)) by lia. split.
  - intros H k K.
    pose proof (lower (w-1) (fun i => cost t i / (w-i)) k ltac:(lia)) as B.
    pose proof (Nat.Div0.mul_div_le (cost t k) (w-k)). nia.
  - intro H. destruct (attains (w-1) (fun i => cost t i / (w-i))) as [k [K E]].
    rewrite E. apply Nat.div_le_lower_bound; [lia|].
    rewrite Nat.mul_sub_distr_r. specialize (H k ltac:(lia)). lia.
Qed.

Theorem grant n t w : 0 < w -> n <> 0 -> NoDup (members t) ->
  (n <= ceiling t w <-> exists plan, fits_batch (jobs n t w) free plan).
Proof.
  intros W N U. rewrite capacity by assumption. split.
  - intro B. eexists. exact (construct n free N (fun _ _ => 0) t w U B).
  - intros [plan P]. exact (necessary n free t w plan P).
Qed.
End View.

(* Both left sites offer eight slots and take two copies of one unit.
   Their capacity for several units differs even with the same right site. *)
Definition two_sites := Branch 3 (Branch 2 (Disk 0 1) (Disk 1 1)) (Disk 2 1).
Example same_site_total :
  ceiling (fun d => nth d [7;1;4] 0) two_sites 3 = 1 /\
  ceiling (fun d => nth d [4;4;4] 0) two_sites 3 = 4.
Proof. split; reflexivity. Qed.

Print Assumptions truncated.
Print Assumptions capacity.
Print Assumptions grant.
End CapacityProfile.

Module FlatCredit.
Import MixedSpace.

(* The local roster has no branch caps. Keep only the w-1 largest
   balances, in decreasing order. The rest need not be sorted. *)
Fixpoint leading (heads rest : list nat) :=
  match heads with
  | [] => True
  | x :: xs => (forall c, In c (xs ++ rest) -> c <= x) /\ leading xs rest
  end.
Fixpoint credit (heads rest : list nat) :=
  match heads with
  | [] => space rest
  | _ :: xs => Nat.min (space (heads ++ rest) / S (length heads)) (credit xs rest)
  end.

Lemma bounds n xs : Nat.min n (space xs) <= total xs (Nat.min n) <= space xs.
Proof. unfold total, space. induction xs; cbn [fold_right]; lia. Qed.

Lemma uncapped n xs : (forall c, In c xs -> c <= n) -> total xs (Nat.min n) = space xs.
Proof.
  unfold total, space. induction xs as [|x xs IH]; cbn [fold_right]; [auto|].
  intro H. rewrite IH by (intros; apply H; now right).
  rewrite Nat.min_r by (apply H; now left). reflexivity.
Qed.

(* Same supply test as Uniform on distinct eligible leaves. Removing
   the largest member reduces the required width by one. If even it
   cannot spend n slots, every balance contributes its full value. *)
Theorem capacity n heads rest : leading heads rest ->
  (n <= credit heads rest <->
   S (length heads) * n <= total (heads ++ rest) (Nat.min n)).
Proof.
  induction heads as [|x xs IH].
  - pose proof (bounds n rest). cbn [credit length app Nat.mul]. lia.
  - intros [H L]. cbn [credit length app]. rewrite Nat.min_glb_iff, (IH L).
    set (ys := xs ++ rest) in *.
    assert (D : n <= space (x :: ys) / S (S (length xs)) <->
                S (S (length xs)) * n <= space (x :: ys)).
    { split; [intro B|apply Nat.div_le_lower_bound; lia].
      eapply Nat.le_trans; [apply Nat.mul_le_mono_l; exact B|apply Nat.Div0.mul_div_le]. }
    rewrite D. pose proof (bounds n ys).
    change (space (x :: ys)) with (x + space ys).
    change (total (x :: ys) (Nat.min n)) with (Nat.min n x + total ys (Nat.min n)).
    rewrite Nat.mul_succ_l. destruct (le_dec n x); [lia|].
    rewrite uncapped by (intros; specialize (H _ ltac:(eassumption)); lia). lia.
Qed.
Print Assumptions capacity.
End FlatCredit.

Module MixedWidths.
Import CapacityProfile.
Section View.
Variable free : nat -> nat.

(* C[k] is the least total balance one must remove to leave at most k
   usable targets for one object. Keep the decomposing cut as a witness. *)
Lemma witness t k : exists cut,
  slots 1 (outside cut t) <= k /\ total cut free <= cost free t k.
Proof.
  revert k. induction t as [d lim|c l L r R]; intro k; cbn [cost].
  - destruct lim, k; [exists []|exists []|exists [d]|exists []];
      cbn; try rewrite Nat.eqb_refl; cbn; lia.
  - destruct (c <=? k) eqn:E.
    + apply Nat.leb_le in E. exists []. cbn [slots outside total fold_right]. lia.
    + destruct (attains k (fun i => cost free l i + cost free r (k-i))) as [i [I A]].
      destruct (L i) as [a [P F]]. destruct (R (k-i)) as [b [Q G]].
      exists (a ++ b). split.
      * pose proof (Uniform.shrink l a (a ++ b) (incl_appl _ (incl_refl _))).
        pose proof (Uniform.shrink r b (a ++ b) (incl_appr _ (incl_refl _))).
        cbn [slots outside]. lia.
      * rewrite Uniform.cut_cost, A. lia.
Qed.

(* Charge a removed disk only in the subtree that actually contains it. *)
Definition debit cut t := total cut (fun d => uses (members t) d * free d).

Lemma branch_cost cut c l r : debit cut (Branch c l r) = debit cut l + debit cut r.
Proof.
  unfold debit, uses. cbn [members]. induction cut; [reflexivity|].
  unfold total in *. cbn [fold_right] in *. rewrite count_occ_app, Nat.mul_add_distr_r. lia.
Qed.

Lemma cut_lower cut t k : slots 1 (outside cut t) <= k -> cost free t k <= debit cut t.
Proof.
  revert k. induction t as [d lim|c l L r R]; intro k; cbn [slots outside cost].
  - destruct k, lim; cbn [Nat.eqb Nat.leb andb]; try lia.
    destruct (existsb (Nat.eqb d) cut) eqn:E; [|cbn; lia].
    intros _. unfold debit. cbn [members].
    pose proof (counted cut d E) as B.
    assert (M : total cut (fun x => uses [d] x * free x) = total cut (uses [d]) * free d).
    { clear E B. induction cut as [|x xs IH]; [reflexivity|].
      unfold total in *. cbn [fold_right] in *. rewrite Nat.mul_add_distr_r.
      destruct (Nat.eq_dec x d) as [->|N]; [lia|].
      assert (uses [d] x = 0) by (unfold uses; simpl; destruct (Nat.eq_dec d x); congruence).
      rewrite H. lia. }
    rewrite M. nia.
  - rewrite branch_cost. destruct (c <=? k) eqn:E; [lia|]. apply Nat.leb_gt in E.
    intro H. set (i:= slots 1 (outside cut l)) in *.
    pose proof (lower k (fun x => cost free l x + cost free r (k-x)) i ltac:(lia)) as B.
    cbv beta in B. specialize (L i ltac:(lia)). specialize (R (k-i) ltac:(lia)). lia.
Qed.

Variable batch : list request.
Variable t : tree.
Hypothesis unique : NoDup (members t).
Hypothesis shared : forall r, In r batch -> policy r = t.
Definition demand k := total batch (fun r => width r - k).
Definition within extra := forall k, demand k <= cost free t k + extra.

(* A budget of missing slots bounds every disk cut exactly when it
   bounds the excess demand of each width threshold. *)
Theorem cuts extra : within extra <->
  forall cut, total batch (unavoidable cut) <= total cut free + extra.
Proof.
  split.
  - intros H cut. set (k:= slots 1 (outside cut t)).
    specialize (H k). pose proof (cut_lower cut t k (Nat.le_refl k)) as B.
    assert (D : debit cut t <= total cut free).
    { apply monotone. intros d _. unfold uses.
      pose proof (proj1 (NoDup_count_occ Nat.eq_dec _) unique d). nia. }
    transitivity (demand k); [|lia]. apply monotone. intros r I.
    unfold unavoidable, k. rewrite (shared r I). lia.
  - intros H k. destruct (witness t k) as [cut [P F]]. specialize (H cut).
    transitivity (total batch (unavoidable cut)); [|lia]. apply monotone.
    intros r I. unfold unavoidable. rewrite (shared r I). lia.
Qed.

Theorem necessary plan : fits_batch batch free plan -> within 0.
Proof.
  intro F. apply cuts. intro cut. rewrite Nat.add_0_r. exact (batch_bound cut _ _ _ F).
Qed.

(* Only the k < w thresholds change on adding n more width-w units. *)
Definition additional w := least (w-1) (fun k => (cost free t k - demand k) / (w-k)).
Theorem headroom n w : 0 < w -> within 0 ->
  (n <= additional w <-> forall k, demand k + (w-k)*n <= cost free t k).
Proof.
  intros W H. unfold additional. split.
  - intros N k. specialize (H k). destruct (lt_dec k w) as [K|K].
    + pose proof (lower (w-1) (fun i => (cost free t i - demand i) / (w-i)) k ltac:(lia)) as B.
      pose proof (Nat.Div0.mul_div_le (cost free t k - demand k) (w-k)). nia.
    + replace (w-k) with 0 by lia. lia.
  - intro B. destruct (attains (w-1) (fun i => (cost free t i - demand i) / (w-i))) as [k [K E]].
    rewrite E. apply Nat.div_le_lower_bound; [lia|]. specialize (B k). lia.
Qed.
End View.

Print Assumptions cuts.
Print Assumptions necessary.
Print Assumptions headroom.
End MixedWidths.

Module ByteQuote.
(* Common charges are independent of target choice, not necessarily equal
   on different disks. Extend the balances and charges by zero off-roster.
   Part prices are positive, even on disks where no payload is allowed. *)
Section Quote.
Variables budget price : nat -> nat.
Variable common : nat -> nat -> nat.
Hypothesis positive : forall d, price d <> 0.
Definition balance n d := (budget d - common n d) / price d.
Definition covered n := forall d, common n d <= budget d.
Definition payable n t w plan :=
  (forall r, In r (Uniform.jobs n t w) ->
     legal 1 (policy r) (plan r) /\ length (plan r) = width r) /\
  (forall d, common n d + price d *
    total (Uniform.jobs n t w) (fun r => uses (plan r) d) <= budget d).

(* Nat subtraction would otherwise silently turn a deficit into zero slots.
   This matters even if the deficient disk is absent from the policy tree. *)
Lemma charge n d count : common n d + price d * count <= budget d <->
  common n d <= budget d /\ count <= balance n d.
Proof.
  unfold balance. split.
  - intro H. split; [lia|]. apply Nat.div_le_lower_bound; [apply positive|lia].
  - intros [H C]. apply Nat.mul_le_mono_l with (p := price d) in C.
    pose proof (Nat.Div0.mul_div_le (budget d - common n d) (price d)). lia.
Qed.
Lemma reprice n t w plan : payable n t w plan <->
  covered n /\ fits_batch (Uniform.jobs n t w) (balance n) plan.
Proof.
  split.
  - intros [P H]. assert (B := fun d => proj1 (charge n d _) (H d)).
    split; [intro d; exact (proj1 (B d))|]. split; [exact P|intro d; exact (proj2 (B d))].
  - intros [C [P H]]. split; [exact P|]. intro d. apply charge. split; auto.
Qed.
Definition admits n t w := covered n /\ w*n <= Uniform.supply n (balance n) t.
Theorem exact n t w : n <> 0 -> NoDup (members t) ->
  admits n t w <-> exists plan, payable n t w plan.
Proof.
  intros N U. split.
  - intros [C S]. eexists. apply reprice. split; [exact C|].
    exact (Uniform.construct n _ N (fun _ k => k) t w U S).
  - intros [plan P]. apply reprice in P as [C F].
    split; [exact C|exact (Uniform.necessary _ _ _ _ _ F)].
Qed.

(* A price step when the reserved generation range runs out is allowed.
   Removing a suffix cannot make the common bill more expensive. *)
Theorem smaller m n t w : m <> 0 -> m <= n -> NoDup (members t) ->
  (forall d, common m d <= common n d) -> admits n t w -> admits m t w.
Proof.
  intros M H U C A. apply (proj1 (exact n t w ltac:(lia) U)) in A as [plan [P B]].
  apply (proj2 (exact m t w M U)). exists plan.
  assert (E : Uniform.jobs n t w = Uniform.jobs m t w ++
    map (fun i => Request i w t) (seq m (n-m))).
  { unfold Uniform.jobs. replace n with (m+(n-m)) at 1 by lia.
    now rewrite seq_app, map_app. }
  rewrite E in P, B. split.
  - intros r I. apply P. apply in_or_app. now left.
  - intro d. specialize (B d). specialize (C d).
    assert (L : forall (xs ys : list request) f, total xs f <= total (xs ++ ys) f).
    { unfold total. intros xs ys f. rewrite fold_right_app. induction xs; simpl; lia. }
    specialize (L (Uniform.jobs m t w) (map (fun i => Request i w t) (seq m (n-m)))
      (fun r => uses (plan r) d)). nia.
Qed.
End Quote.

(* One class of disks with the same payload price and common charge.
   Query a rank of byte remainders instead of rewriting every balance. *)
Section EqualCost.
Variable p : nat.
Hypothesis unit_price : p <> 0.
Definition borrow b c := if b mod p <? c mod p then 1 else 0.
Lemma local_bill b c : c <= b ->
  (b-c)/p + c/p + borrow b c = b/p.
Proof.
  intro H. pose proof (Nat.div_mod b p unit_price).
  pose proof (Nat.div_mod c p unit_price).
  pose proof (Nat.div_mod (b-c) p unit_price).
  pose proof (Nat.mod_upper_bound b p unit_price).
  pose proof (Nat.mod_upper_bound c p unit_price).
  pose proof (Nat.mod_upper_bound (b-c) p unit_price).
  unfold borrow. destruct (Nat.ltb_spec (b mod p) (c mod p)); nia.
Qed.
Definition remaining c b := (b-c)/p.
Definition ranked rows c := total rows (fun b => b/p) -
  (length rows * (c/p) + total rows (fun b => borrow b c)).
Theorem sum_exact rows c : Forall (fun b => c <= b) rows ->
  ranked rows c = MixedSpace.space (map (remaining c) rows).
Proof.
  intro H. unfold ranked.
  assert (E : total rows (fun b => b/p) = MixedSpace.space (map (remaining c) rows) +
    length rows * (c/p) + total rows (fun b => borrow b c)).
  { unfold total, remaining, MixedSpace.space. induction H as [|b xs B _ IH]; [reflexivity|].
    cbn [fold_right map length Nat.mul]. pose proof (local_bill b c B). lia. }
  lia.
Qed.
Lemma largest_exact rows c :
  MixedSpace.largest (map (remaining c) rows) = remaining c (MixedSpace.largest rows).
Proof.
  unfold remaining, MixedSpace.largest. induction rows as [|b xs IH].
  - cbn [fold_right map]. symmetry. now apply Nat.div_small; lia.
  - cbn [fold_right map]. rewrite IH.
    destruct (le_dec b (fold_right Nat.max 0 xs)) as [L|L].
    + rewrite Nat.max_r by (apply Nat.Div0.div_le_mono; lia). now rewrite Nat.max_r by lia.
    + rewrite Nat.max_l by (apply Nat.Div0.div_le_mono; lia). now rewrite Nat.max_l by lia.
Qed.
Theorem pair_quote rows c s m : Forall (fun b => c <= b) rows ->
  (MixedSpace.feasible (map (remaining c) rows) s m <->
    s + 2*m <= ranked rows c /\ m + remaining c (MixedSpace.largest rows) <= ranked rows c).
Proof.
  intro H. rewrite MixedSpace.joint_limit, largest_exact, sum_exact by assumption. reflexivity.
Qed.
End EqualCost.

(* Same byte sum, maximum and count of whole slots before the bill.
   After a two-byte bill on each disk, only the first Pool fits two pairs. *)
Example two_pairs : ranked 4 [10;6;6] 2 = 4 /\ ranked 4 [10;5;7] 2 = 3.
Proof. split; reflexivity. Qed.

Print Assumptions exact.
Print Assumptions smaller.
Print Assumptions pair_quote.
End ByteQuote.

Module SyncCuts.
(* A grant covers n whole, interchangeable first fills. A nonempty batch
   pays a per-unit cost and a publication fee at its new position. No reuse
   or change in placement constraints. Idle syncs have no append cost. *)
Definition partition n batches :=
  Forall (fun k => 0 < k) batches /\ fold_right Nat.add 0 batches = n.

Section Costs.
Variable per_unit : nat -> nat.
Variable fee : nat -> nat -> nat.
Fixpoint bill start batches d := match batches with
  | [] => 0
  | k :: rest => k * per_unit d + fee (start+k) d + bill (start+k) rest d
  end.
Fixpoint reserve start n d := match n with
  | 0 => 0
  | S m => per_unit d + fee (S start) d + reserve (S start) m d
  end.

Lemma settle start k n d : 0 < k ->
  k * per_unit d + fee (start+k) d + reserve (start+k) n d <= reserve start (k+n) d.
Proof.
  destruct k as [|k]; [lia|]. intros _. revert start.
  induction k as [|k IH]; intro start.
  - rewrite Nat.add_1_r. cbn [Nat.add reserve Nat.mul]. lia.
  - specialize (IH (S start)). rewrite Nat.add_succ_r.
    change (S (S k) * per_unit d + fee (S start + S k) d + reserve (S start + S k) n d <=
      per_unit d + fee (S start) d + reserve (S start) (S k+n) d).
    rewrite Nat.mul_succ_l. lia.
Qed.

Theorem any_partition start n batches d : partition n batches ->
  bill start batches d <= reserve start n d.
Proof.
  intros [P <-]. revert start. induction P as [|k rest H P IH]; intro start.
  - reflexivity.
  - cbn [fold_right bill]. specialize (IH (start+k)).
    eapply Nat.le_trans; [|apply settle; exact H]. lia.
Qed.

Lemma singles n : partition n (repeat 1 n).
Proof.
  induction n as [|n [P E]]; split; simpl; auto; constructor; auto.
Qed.
Lemma attained start n d : bill start (repeat 1 n) d = reserve start n d.
Proof.
  revert start. induction n; intro start; [reflexivity|].
  cbn [bill reserve repeat]. rewrite Nat.add_1_r, IHn. lia.
Qed.

(* The full common bill buys one plan that works for every schedule. *)
Theorem exact budget price start n t w : (forall d, price d <> 0) ->
  n <> 0 -> NoDup (members t) ->
  (ByteQuote.admits budget price (reserve start) n t w <->
    exists plan, forall batches, partition n batches ->
      ByteQuote.payable budget price (fun _ => bill start batches) n t w plan).
Proof.
  intros P N U. rewrite (ByteQuote.exact budget price _ P n t w N U). split.
  - intros [plan [L B]]. exists plan. intros batches H. split; [exact L|].
    intro d. specialize (B d). pose proof (any_partition start n batches d H). lia.
  - intros [plan H]. specialize (H _ (singles n)) as [L B]. exists plan.
    split; [exact L|]. intro d. rewrite <- attained. apply B.
Qed.

(* Even an allocator that knows the schedule before choosing targets must
   fund the same bound, since the caller can force each fill separately. *)
Theorem adaptive budget price start n t w : (forall d, price d <> 0) ->
  n <> 0 -> NoDup (members t) ->
  (ByteQuote.admits budget price (reserve start) n t w <->
    forall batches, partition n batches -> exists plan,
      ByteQuote.payable budget price (fun _ => bill start batches) n t w plan).
Proof.
  intros P N U. split.
  - rewrite (exact budget price start n t w P N U).
    intros [plan H] batches B. exists plan. apply H, B.
  - rewrite (ByteQuote.exact budget price _ P n t w N U).
    intro H. destruct (H _ (singles n)) as [plan [L B]]. exists plan.
    split; [exact L|]. intro d. rewrite <- attained. apply B.
Qed.
End Costs.

Theorem affine per_unit fixed step start n d :
  2 * reserve per_unit (fun j i => fixed i + step i * j) start n d =
  n * (2 * (per_unit d + fixed d) + step d * (2 * start + n + 1)).
Proof.
  revert start. induction n as [|n IH]; intro start; [reflexivity|].
  specialize (IH (S start)). cbn [reserve]. nia.
Qed.

(* Fixed number of nonempty publications, at most limit units apiece.
   Delay each cut as far as possible, leaving one unit for each later cut. *)
Section Ordered.
Variable limit : nat.
Fixpoint latest n m := match m with
  | 0 => []
  | S j => let k := Nat.min limit (n-j) in k :: latest (n-k) j
  end.

Lemma first_batch n j : S j <= n -> n <= limit * S j ->
  let k := Nat.min limit (n-j) in
  0 < k /\ k <= limit /\ j <= n-k /\ n-k <= limit*j.
Proof. rewrite Nat.mul_succ_r. nia. Qed.

Theorem latest_fits n m : m <= n -> n <= limit*m ->
  partition n (latest n m) /\ length (latest n m) = m /\
  Forall (fun k => k <= limit) (latest n m).
Proof.
  revert n. induction m as [|m IH]; intros n A B.
  - rewrite Nat.mul_0_r in B. replace n with 0 by lia. repeat split; constructor.
  - destruct (first_batch _ _ A B) as [P [L [M N]]].
    destruct (IH _ M N) as [[F E] [H T]]. cbn [latest length].
    split.
    + split; [constructor; assumption|cbn [fold_right]; lia].
    + split; [congruence|constructor; assumption].
Qed.

Variable per_unit : nat -> nat.
Variable fee : nat -> nat -> nat.
Hypothesis rising : forall d i j, i <= j -> fee i d <= fee j d.

(* The latest schedule is already ahead by delta units at this cut.
   Compare the two remaining bills after accounting for those units. *)
Lemma suffix_bill start n m delta batches d :
  m <= n -> n <= limit*m -> partition (n+delta) batches -> length batches = m ->
  Forall (fun k => k <= limit) batches ->
  bill per_unit fee start batches d <= delta*per_unit d +
    bill per_unit fee (start+delta) (latest n m) d.
Proof.
  revert start n delta batches. induction m as [|m IH]; intros start n delta [|x rest] A B [P E] H L;
    try discriminate; [cbn [bill]; lia|].
  inversion P as [|? ? X R]; subst. inversion L as [|? ? Y T]; subst.
  cbn [length] in H. injection H as H. cbn [fold_right] in E.
  destruct (first_batch _ _ A B) as [K [D [M N]]].
  cbn [bill latest]. set (k := Nat.min limit (n-m)) in *.
  assert (W : m <= fold_right Nat.add 0 rest).
  { rewrite <- H. clear -R. induction R; cbn [length fold_right]; lia. }
  assert (XK : x <= delta+k) by (unfold k; lia).
  assert (Q : partition (n-k+(delta+k-x)) rest).
  { split; [exact R|unfold k in *; lia]. }
  specialize (IH (start+x) (n-k) (delta+k-x) rest M N Q H T).
  replace (start+x+(delta+k-x)) with (start+delta+k) in IH by lia.
  pose proof (rising d (start+x) (start+delta+k) ltac:(lia)).
  assert (U : (delta+k-x)*per_unit d+x*per_unit d = delta*per_unit d+k*per_unit d).
  { rewrite <- !Nat.mul_add_distr_r. f_equal. lia. }
  lia.
Qed.

Theorem latest_bound start n m batches d :
  m <= n -> n <= limit*m -> partition n batches -> length batches = m ->
  Forall (fun k => k <= limit) batches ->
  bill per_unit fee start batches d <= bill per_unit fee start (latest n m) d.
Proof.
  intros A B P H L. pose proof (suffix_bill start n m 0 batches d A B) as S.
  rewrite !Nat.add_0_r in S. exact (S P H L).
Qed.
End Ordered.

Print Assumptions latest_fits.
Print Assumptions latest_bound.
Print Assumptions settle.
Print Assumptions exact.
Print Assumptions adaptive.
Print Assumptions affine.
End SyncCuts.
