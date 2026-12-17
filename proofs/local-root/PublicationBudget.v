(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One verified allocation view. A coordinate names one fungible resource on
   one member. The caller accounts for geometry separately, enumerates every
   affected coordinate, and supplies conservative costs for EVERY legal cut.
   A settlement is a known outcome, never a guess after a lost reply. *)
Record outcome := Cost { consumed : nat; still_owed : nat }.
Definition retained r := consumed r + still_owed r.
Record bill := Bill {
  concurrent : nat;                (* peak outside the exclusive turn *)
  previous : outcome;             (* predecessor wins, including stranded work *)
  successor : outcome;            (* successor wins, including retained debt *)
  exclusive : nat                 (* total peak while holding the turn *)
}.
Definition base q := Nat.max (concurrent q)
  (Nat.max (retained (previous q)) (retained (successor q))).
Definition extra q := exclusive q - base q.
Definition outcome_of q (selected : bool) := if selected then successor q else previous q.

Section Budget.
Context {K : Type}.
Definition row := K -> bill.
Variable k : K.
Fixpoint held (xs : list row) : nat :=
  match xs with [] => 0 | q :: more => base (q k) + held more end.
Fixpoint scratch (xs : list row) : nat :=
  match xs with [] => 0 | q :: more => Nat.max (extra (q k)) (scratch more) end.
Definition charge xs := held xs + scratch xs.

(* The small flat fold and a tree split at any row agree. *)
Theorem combine l r :
  held (l ++ r) = held l + held r /\
  scratch (l ++ r) = Nat.max (scratch l) (scratch r).
Proof. induction l as [|a l [H S]]; simpl; lia. Qed.

(* Necessary and sufficient for these independent bounds with at most ONE
   extra live. Parallel staging, orphan bytes and promises are not scratch. *)
Theorem exact_turn_budget xs n :
  charge xs <= n <->
    held xs <= n /\ (forall q, In q xs -> held xs + extra (q k) <= n).
Proof.
  unfold charge. generalize (held xs) as h. intro h. induction xs as [|a xs IH].
  - simpl. split; [intuition lia|intuition lia].
  - simpl. split.
    + intro H. destruct (proj1 IH ltac:(lia)) as [_ T].
      split; [lia|]. intros q [<-|Q]; [lia|now apply T].
    + intros [B T]. assert (A := T a (or_introl eq_refl)).
      assert (D : h + scratch xs <= n) by (apply IH; firstorder).
      lia.
Qed.

(* Pool selection may settle any one row. Subtract its real occupancy and
   keep its outstanding promises, with the full budget for all other rows. *)
Theorem settle_one l (q : row) r selected n :
  charge (l ++ q :: r) <= n ->
  let out := outcome_of (q k) selected in
  consumed out <= n /\ still_owed out + charge (l ++ r) <= n - consumed out.
Proof.
  pose proof (combine l (q :: r)) as [H S]. pose proof (combine l r) as [A B].
  unfold charge. cbn [held scratch] in H, S. unfold outcome_of, base, retained in *.
  destruct selected; simpl; lia.
Qed.
End Budget.

Section Pool.
Context {K : Type}.
Variable keys : list K.
Definition funded (limit : K -> nat) (xs : list (@row K)) :=
  forall k, In k keys -> charge k xs <= limit k.

(* The caller validates identity and owns the old row and the ledger revision
   through this one swap. The new rows include any changed sibling prices. *)
Definition try_swap (limit : K -> nat) old next :=
  if forallb (fun k => charge k next <=? limit k) keys then next else old.
Theorem all_or_none limit old next :
  (funded limit next /\ try_swap limit old next = next) \/
  ((exists k, In k keys /\ limit k < charge k next) /\ try_swap limit old next = old).
Proof.
  unfold try_swap. destruct (forallb _ keys) eqn:E.
  - left. split; [|reflexivity]. rewrite forallb_forall in E. unfold funded.
    intros k H. apply Nat.leb_le. now apply E.
  - right. split; [|reflexivity].
    assert (existsb (fun k => negb (charge k next <=? limit k)) keys = true) as W.
    { clear old. induction keys as [|k ks IH]; simpl in *; [discriminate|].
      destruct (charge k next <=? limit k); simpl in *; auto. }
    apply existsb_exists in W as [k [I L]]. exists k. split; [exact I|].
    now apply Nat.leb_gt, negb_true_iff.
Qed.

(* Remaining capacity excludes both actual consumption and the surviving
   entitlement. One Pool decision chooses the branch on every member. *)
Definition remainder (limit : K -> nat) (q : @row K) selected (k : K) :=
  limit k - retained (outcome_of (q k) selected).
Inductive settles : list (@row K) -> (K -> nat) -> list (@row K) ->
                    (K -> nat) -> (K -> nat) -> Prop :=
  | stop xs limit : settles xs limit xs limit (fun _ => 0)
  | turn l q r selected limit rest final paid :
      settles (l ++ r) (remainder limit q selected) rest final paid ->
      settles (l ++ q :: r) limit rest final
        (fun k => retained (outcome_of (q k) selected) + paid k).
Theorem every_order xs limit rest final paid :
  settles xs limit rest final paid -> funded limit xs ->
  funded final rest /\ (forall k, In k keys -> paid k + final k = limit k).
Proof.
  intros T. induction T as [|l q r selected limit rest final paid T IH].
  - intro F. split; [exact F|reflexivity].
  - intro F. assert (R : funded (remainder limit q selected) (l ++ r)).
    { intros k I. unfold remainder, retained.
      pose proof (settle_one k l q r selected _ (F k I)) as S. cbn zeta in S. lia. }
    destruct (IH R) as [Final Balance]. split; [exact Final|].
    intros k I. specialize (Balance k I). unfold remainder, retained in *.
    pose proof (settle_one k l q r selected _ (F k I)) as S. cbn zeta in S. lia.
Qed.
End Pool.

(* With 6 units of grant intact, a cut can strand 2 more units. A quote of
   max(6,7) covers the successor but cannot restore the predecessor. *)
Definition file (_ : bool) := Bill 8 (Cost 2 6) (Cost 7 0) 10.
Definition volume (_ : bool) := Bill 3 (Cost 3 0) (Cost 5 0) 7.
Example preselection_loss : Nat.max 6 7 < base (file true).
Proof. repeat constructor. Qed.
Example sharing_requires_exclusion :
  charge true [file;volume] = 15 /\ exclusive (file true) + exclusive (volume true) = 17.
Proof. split; reflexivity. Qed.
Example spare_capacity_elsewhere_cannot_pay :
  try_swap [true;false] (fun k => if k then 14 else 16) [file] [file;volume] = [file].
Proof. reflexivity. Qed.

Module FinalClose.
Section Pool.
Context {K : Type}.

(* Close starts only after all publication turns and their temporary work
   have ended. Permanent consumption and surviving promises stay charged. *)
Fixpoint survives (k : K) (xs : list (@row K)) : nat :=
  match xs with
  | [] => 0
  | q :: more => Nat.max (retained (previous (q k))) (retained (successor (q k)))
                 + survives k more
  end.
Lemma split_rows k l r : survives k (l ++ r) = survives k l + survives k r.
Proof. induction l; simpl; lia. Qed.

Lemma paid_bound xs limit rest final paid k :
  settles xs limit rest final paid -> paid k + survives k rest <= survives k xs.
Proof.
  intro S. induction S as [|l q r selected limit rest final paid S IH].
  - simpl. lia.
  - rewrite split_rows in IH |- *. cbn [survives]. unfold outcome_of.
    destruct selected; lia.
Qed.

(* For any ONE short coordinate there is a sequence attaining its bound.
   Each turn still makes the same decision across all members. *)
Lemma worst_order k xs (limit : K -> nat) :
  exists final paid, settles xs limit [] final paid /\ paid k = survives k xs.
Proof.
  revert limit. induction xs as [|q xs IH]; intro limit.
  - exists limit, (fun _ => 0). split; [constructor|reflexivity].
  - set (pick := retained (previous (q k)) <=? retained (successor (q k))).
    destruct (IH (remainder limit q pick)) as [final [paid [S P]]].
    exists final, (fun j => retained (outcome_of (q j) pick) + paid j). split.
    + exact (turn [] q xs pick limit [] final paid S).
    + cbn [survives]. unfold outcome_of, pick. rewrite P.
      destruct (Nat.leb_spec0 (retained (previous (q k))) (retained (successor (q k)))); lia.
Qed.

(* One stable upper bound per coordinate for the entire terminal plan,
   additional to surviving charges. No overlap with temporary work. *)
Variables (keys : list K) (close : K -> nat).
Definition peak k xs := Nat.max (charge k xs) (survives k xs + close k).
Definition covered (limit : K -> nat) xs := forall k, In k keys -> peak k xs <= limit k.

Lemma live limit xs : covered limit xs -> funded keys limit xs.
Proof. intros H k I. specialize (H k I). unfold peak in H. lia. Qed.

Theorem handoff xs limit rest final paid :
  settles xs limit rest final paid -> covered limit xs -> covered final rest.
Proof.
  intros S H k I.
  destruct (every_order keys _ _ _ _ _ S (live _ _ H)) as [F B].
  specialize (F k I). specialize (B k I). specialize (H k I).
  pose proof (paid_bound _ _ _ _ _ k S). unfold peak in *. lia.
Qed.

Theorem exact_budget limit xs :
  covered limit xs <-> funded keys limit xs /\
    (forall final paid, settles xs limit [] final paid ->
      forall k, In k keys -> close k <= final k).
Proof.
  split.
  - intro H. split; [now apply live|]. intros final paid S k I.
    pose proof (handoff _ _ _ _ _ S H k I) as F. unfold peak in F. cbn [survives] in F. lia.
  - intros [F C] k I. destruct (worst_order k xs limit) as [final [paid [S P]]].
    pose proof (proj2 (every_order keys _ _ _ _ _ S F) k I).
    specialize (C final paid S k I). specialize (F k I). unfold peak. lia.
Qed.
End Pool.

Example last_turn : peak (fun _ => 4) true [file; volume] = 17.
Proof. reflexivity. Qed.

Print Assumptions handoff.
Print Assumptions exact_budget.
End FinalClose.

Module Restore.
Section Coordinate.
Context {K : Type} (k : K) (edit : @row K) (others : list (@row K)).

(* One stable predecessor and the same outstanding promises on retry.
   A reconciled loss can strand up to this much ADDITIONAL occupancy.
   Unknown outcomes cannot take this transition. *)
Definition stranded := consumed (previous (edit k)).
Fixpoint payable retries free :=
  charge k (edit :: others) <= free /\
  match retries with
  | 0 => True
  | S r => forall loss, loss <= stranded -> loss <= free /\ payable r (free - loss)
  end.

Lemma retry_cost retries free :
  payable retries free <-> charge k (edit :: others) + retries * stranded <= free.
Proof.
  revert free. induction retries as [|r IH]; intro free.
  - cbn [payable Nat.mul]. lia.
  - cbn [payable Nat.mul]. split.
    + intros [_ All]. destruct (All stranded (Nat.le_refl _)) as [L P].
      apply IH in P. lia.
    + intro F. split; [lia|]. intros loss L. split; [lia|]. apply IH. lia.
Qed.

(* Exclude the hard recovery floor before counting free space. The draw
   belongs to this edit alone, disjoint from all existing sibling rows. *)
Definition top_up retries draw :=
  base (edit k) + (extra (edit k) - scratch k others) + retries * stranded - draw.

Theorem exact_top_up retries draw spare :
  top_up retries draw <= spare <->
  payable retries (charge k others + draw + spare).
Proof.
  rewrite retry_cost. unfold top_up, charge. cbn [held scratch]. lia.
Qed.

(* At any prefix of losses either final decision must leave the branch's
   promises and the entire sibling ledger payable. *)
Theorem settle_after_retries retries free lost selected :
  payable retries free -> lost <= retries * stranded ->
  let out := outcome_of (edit k) selected in
  lost + consumed out + still_owed out + charge k others <= free.
Proof.
  intros F L. apply retry_cost in F.
  pose proof (settle_one k [] edit others selected (free - lost) ltac:(simpl; lia)) as S.
  cbn [app] in S. cbn zeta in S |- *. lia.
Qed.
End Coordinate.

(* The sibling already holds two units of the exclusive peak. A draw of
   nine covers one attempt but not two reconciled losses and a final try. *)
Definition restore (_ : bool) := Bill 3 (Cost 2 4) (Cost 4 2) 10.
Example second_cut :
  map (fun r => top_up true restore [volume] r 9) [0;1;2] = [0;1;3].
Proof. reflexivity. Qed.

Print Assumptions exact_top_up.
Print Assumptions settle_after_retries.
End Restore.

(* One fixed-layout resource, with one outstanding root per independent
   publication. The per-row amount excludes the root. The owner supplies
   both prices and all other costs, and fences an unknown outcome. *)
Fixpoint pending_cost (price : nat) (bodies : list nat) : nat :=
  match bodies with
  | [] => 0
  | body :: more => body + price + pending_cost price more
  end.

Theorem price_summary price bodies :
  pending_cost price bodies = list_sum bodies + length bodies * price.
Proof. induction bodies; simpl; lia. Qed.

(* Preview growth at the new price on every row. Do not spend a reduction
   until selection. This is the sibling component, not the edit's own bill. *)
Theorem preview_growth old next bodies :
  pending_cost old bodies + length bodies * (next - old) =
  Nat.max (pending_cost old bodies) (pending_cost next bodies).
Proof. rewrite !price_summary. destruct (Nat.le_ge_cases old next); nia. Qed.

Theorem release_repriced price l body r :
  pending_cost price (l ++ body :: r) =
  body + price + pending_cost price (l ++ r).
Proof. induction l; simpl; lia. Qed.

(* Sealing a file spends the payload, not the publication. Keep the
   unfinished metadata and a repriced root until the actual checkpoint.
   The next editor also funds the larger sibling prices. *)
Theorem stage_before_edit old price bodies payload metadata spent edit available :
  spent <= payload ->
  payload + pending_cost old (metadata :: bodies) <= available ->
  edit + pending_cost old (metadata :: bodies) +
    length (metadata :: bodies) * (price - old) <= available - spent ->
  metadata + price + pending_cost price bodies <= available - spent - edit /\
  metadata + old + pending_cost old bodies <= available - spent.
Proof.
  intros Hspent Hfund Hedit.
  rewrite <- Nat.add_assoc in Hedit.
  rewrite preview_growth in Hedit.
  pose proof (Nat.le_max_r (pending_cost old (metadata :: bodies))
                           (pending_cost price (metadata :: bodies))).
  simpl in *. lia.
Qed.

(* A second selecting writer must fund the already staged filesystem's
   preparation in addition to its root. The first selector may be either
   writer; the other bill and the progress floor survive that turn. *)
Theorem stage_before_peer floor peers file_root prepare peer spent limit :
  floor + peers + file_root + prepare + peer <= limit ->
  (spent <= peer -> floor + peers + file_root + prepare <= limit - spent) /\
  (spent <= file_root + prepare -> floor + peers + peer <= limit - spent).
Proof. lia. Qed.

Theorem root_only_peer_charge_misses_preparation floor peers file_root prepare peer :
  0 < prepare ->
  ~ (floor + peers + file_root + prepare + peer <= floor + peers + file_root + peer).
Proof. lia. Qed.

Print Assumptions stage_before_peer.
Print Assumptions root_only_peer_charge_misses_preparation.
Print Assumptions stage_before_edit.
Print Assumptions price_summary.
Print Assumptions preview_growth.
Print Assumptions release_repriced.
Print Assumptions combine.
Print Assumptions exact_turn_budget.
Print Assumptions settle_one.
Print Assumptions all_or_none.
Print Assumptions every_order.

From Stdlib Require Import Sorting.Permutation.
Module Sealed.
Section Pool.
Context {K : Type}.
(* One finite set of independent rows whose order is now the owner's.
   No additions or repricing. A known settlement leaves its consumption
   and obligations charged. The final job starts after the last row. *)
Variable finish : K -> nat.
Definition kept b := Nat.max (retained (previous b)) (retained (successor b)).
Definition refund b := base b - kept b.
Definition can_start (limit : K -> nat) xs (q : @row K) :=
  forall k, held k xs + extra (q k) <= limit k.
Fixpoint safe (limit : K -> nat) (xs : list (@row K)) : Prop :=
  match xs with
  | [] => forall k, finish k <= limit k
  | q :: more => can_start limit xs q /\
      forall selected, safe (remainder limit q selected) more
  end.

(* Extra room above the held bases. A row cannot spend its own refund. *)
Fixpoint spare (k : K) (xs : list (@row K)) :=
  match xs with
  | [] => finish k
  | q :: more => Nat.max (extra (q k)) (spare k more - refund (q k))
  end.
Theorem exact limit xs :
  safe limit xs <-> forall k, held k xs + spare k xs <= limit k.
Proof.
  revert limit. induction xs as [|q more IH]; intro limit; [reflexivity|].
  cbn [safe]. unfold can_start. split.
  - intros [H T] k. specialize (H k).
    pose proof (proj1 (IH _) (T true) k) as A.
    pose proof (proj1 (IH _) (T false) k) as B.
    cbn [held spare] in *. unfold remainder, outcome_of, refund, kept, base in *. lia.
  - intro H. split.
    + intro k. specialize (H k). cbn [spare] in H. lia.
    + intro selected. apply IH. intro k. specialize (H k).
      cbn [held spare] in H. unfold remainder, outcome_of, refund, kept, base in *.
      destruct selected; lia.
Qed.

Lemma same_base (k : K) xs ys : Permutation xs ys -> held k xs = held k ys.
Proof. intro P. induction P; simpl; lia. Qed.
Lemma remove k l (q : @row K) r :
  spare k (l ++ r) <= spare k (l ++ q :: r) + refund (q k).
Proof. induction l; cbn [app spare]; lia. Qed.

Definition possible limit xs := exists ys, Permutation xs ys /\ safe limit ys.
Definition reserve (limit : K -> nat) (q : @row K) (k : K) := limit k - kept (q k).

(* If any order works, any row which fits now works first. Its worst
   settlement can be reserved per coordinate for the remaining order. *)
Theorem take_first limit q xs : can_start limit (q :: xs) q ->
  (possible limit (q :: xs) <-> possible (reserve limit q) xs).
Proof.
  intros H. split.
  - intros [ys [P F]].
    assert (I : In q ys) by (eapply Permutation_in; [exact P|now left]).
    apply in_split in I as [l [r ->]].
    exists (l ++ r). split.
    + apply Permutation_cons_inv with q. eapply Permutation_trans; [exact P|].
      apply Permutation_sym, Permutation_middle.
    + apply exact. intros k. pose proof (proj1 (exact _ _) F k) as A.
      pose proof (remove k l q r).
      pose proof (proj1 (combine k l (q :: r))) as L.
      pose proof (proj1 (combine k l r)) as R.
      pose proof (same_base k _ _ P) as B.
      cbn [held] in *. unfold reserve, refund, base, kept in *. lia.
  - intros [ys [P F]]. exists (q :: ys). split; [now constructor|].
    apply exact. intro k. pose proof (proj1 (exact _ _) F k) as A. specialize (H k).
    cbn [held spare] in *. rewrite (same_base k _ _ P) in H.
    unfold reserve, refund, base, kept in *. lia.
Qed.

Theorem no_start limit xs : xs <> [] ->
  (forall q, In q xs -> ~ can_start limit xs q) -> ~ possible limit xs.
Proof.
  intros Ne None [ys [P F]]. destruct ys as [|q rest].
  - apply Ne. now apply Permutation_nil, Permutation_sym.
  - apply (None q).
    + eapply Permutation_in; [apply Permutation_sym; exact P|now left].
    + intro k. rewrite (same_base _ _ _ P). exact (proj1 F k).
Qed.
End Pool.
Print Assumptions exact.
Print Assumptions take_first.
Print Assumptions no_start.
End Sealed.

Module Conversion.
(* One member, two prices for the SAME rows. False excludes the single
   conversion window; true adds the uncapped demand at each cut. Parked
   demand belongs to grants outside these rows, not to pending volumes. *)
Definition window cap parked plain full := Nat.min (plain + cap) (full + parked).
Definition quote cap parked (xs : list (@row bool)) :=
  window cap parked (charge false xs) (charge true xs).

(* Both bounds must cover this cut, though their worst cuts can differ. *)
Theorem covers cap parked plain full cost demand :
  cost <= plain -> cost + demand <= full ->
  cost + Nat.min cap (parked + demand) <= window cap parked plain full.
Proof. unfold window. lia. Qed.

Definition due (q : @row bool) selected := retained (outcome_of (q false) selected).
Definition priced (q : @row bool) (surviving : bool -> nat) :=
  forall s, due q s + surviving s <= retained (outcome_of (q true) s).

(* Transfer just the selected demand into parked. Keep both projections of
   the other writers, even when the cheaper projection changes. *)
Theorem handoff cap parked l q r surviving s : priced q surviving ->
  due q s + quote cap (parked + surviving s) (l ++ r) <= quote cap parked (l ++ q :: r).
Proof.
  intro H. specialize (H s).
  assert (B : forall i, retained (outcome_of (q i) s) + charge i (l ++ r)
                        <= charge i (l ++ q :: r)).
  { intro i. pose proof (settle_one i l q r s _ (Nat.le_refl _)) as A.
    cbn zeta in A. unfold retained. lia. }
  pose proof (B true). pose proof (B false). unfold quote, window, due in *. lia.
Qed.

(* Only after taking the next exclusive turn. Peers hold their bases but
   cannot spend their extra until the handoff. Price the live peak apart
   from the two outcomes, restoring the full peer quote on either exit. *)
Definition turn cap parked peers cost demand :=
  cost + window cap (parked + demand) (held false peers) (held true peers).
Definition split_price cap parked peers q surviving cost demand :=
  let exit s := due q s + quote cap (parked + surviving s) peers in
  Nat.max (turn cap parked peers cost demand) (Nat.max (exit false) (exit true)).

Theorem split_safe cap parked peers q surviving cost demand n :
  split_price cap parked peers q surviving cost demand <= n ->
  (forall b d, b <= held false peers -> b + d <= held true peers ->
     cost + b + Nat.min cap (parked + demand + d) <= n) /\
  (forall s, due q s + quote cap (parked + surviving s) peers <= n).
Proof.
  unfold split_price, turn. intro H. split.
  - intros b d P F. pose proof (covers cap (parked + demand) _ _ _ _ P F). lia.
  - intros []; lia.
Qed.

Theorem refine cap parked l q r surviving cost demand :
  priced q surviving ->
  cost <= base (q false) + extra (q false) ->
  cost + demand <= base (q true) + extra (q true) ->
  split_price cap parked (l ++ r) q surviving cost demand <= quote cap parked (l ++ q :: r).
Proof.
  intros H P F. unfold split_price. apply Nat.max_lub.
  - assert (B : forall i, held i (l ++ r) + (base (q i) + extra (q i))
                          <= charge i (l ++ q :: r)).
    { intro i. pose proof (combine i l (q :: r)) as [A B].
      pose proof (combine i l r) as [D _].
      cbn [held scratch] in A, B. unfold charge. lia. }
    pose proof (B true). pose proof (B false). unfold turn, quote, window. lia.
  - apply Nat.max_lub; apply handoff; exact H.
Qed.

(* At cap 2 the predecessor keeps 4 units and needs 2 of workspace.
   The successor needs 6, with no remaining grant. Neither needs 8. *)
Definition convert (full : bool) :=
  let live := if full then 8 else 4 in
  Bill live (Cost 0 live) (Cost 6 0) live.
Definition left_over (selected : bool) := if selected then 0 else 4.
Example different_peaks :
  priced convert left_over /\ quote 2 0 [convert] = 8 /\
  split_price 2 0 [] convert left_over 4 4 = 6.
Proof. split; [intros []; reflexivity|split; reflexivity]. Qed.
Print Assumptions covers.
Print Assumptions handoff.
Print Assumptions split_safe.
Print Assumptions refine.
End Conversion.
