(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Require Import PublicationBudget.
Import ListNotations.

(* One coordinate of a fixed, ordered maintenance plan. A leaf must cover
   its peak including every losing cut and recovery, and cannot use its own
   return to pay for its debit. Only guaranteed reusable returns count. *)
Record segment := Segment { peak : nat; debit : nat; give : nat }.
Definition leaf bound spent released := Segment (Nat.max bound spent) spent released.
Definition need b after := Nat.max (peak b) (debit b + after - give b).
Definition join a b := Segment (need a (peak b))
  (debit a + debit b) (give a + give b).

(* The tree groups adjacent segments, never reorders them. A segment's
   gross debit may exceed its peak because it contains internal returns. *)
Theorem ordered_join a b after : need (join a b) after = need a (need b after).
Proof. unfold join, need. cbn [peak debit give]. lia. Qed.
Definition summarize := fold_right join (Segment 0 0 0).
Theorem ordered_split left right after :
  need (summarize (left ++ right)) after =
  need (summarize left) (need (summarize right) after).
Proof.
  unfold summarize. induction left as [|a l IH].
  - cbn [app fold_right]. unfold need. cbn [peak debit give]. lia.
  - cbn [app fold_right]. now rewrite !ordered_join, IH.
Qed.

(* Independent forward test: do not credit anything before a verified step.
   The plan excludes uncertain outcomes; callers must stop and reconcile. *)
Fixpoint runs (plan : list segment) n after : Prop :=
  match plan with
  | [] => after <= n
  | b :: rest => peak b <= n /\ debit b <= n /\
      runs rest (n - debit b + give b) after
  end.
Theorem exact_runway plan n after :
  Forall (fun b => debit b <= peak b) plan ->
  (need (summarize plan) after <= n <-> runs plan n after).
Proof.
  intro H. revert n. induction H as [|b rest B _ IH]; intro n.
  - unfold summarize, need. simpl. lia.
  - cbn [summarize fold_right runs]. rewrite ordered_join, <- IH.
    unfold need, summarize. lia.
Qed.

(* At an independently replayable boundary, retain the whole budget for
   every accepted sibling, even if a subsequent optional cleanup refuses. *)
Theorem stop_with_grants {K} (k : K) claims plan n :
  Forall (fun b => debit b <= peak b) plan ->
  need (summarize plan) (charge k claims) <= n ->
  exists left, runs plan n left /\ (forall q, In q claims ->
    held k claims + extra (q k) <= left).
Proof.
  intros H N. exists (charge k claims). split.
  - now apply exact_runway.
  - exact (proj2 (proj1 (exact_turn_budget k claims _ ) (Nat.le_refl _))).
Qed.

(* Keep four sibling units through both phases. Deletion uses two more.
   Required publication uses three, then returns six. Net gain is one. *)
Definition handoff := [leaf 6 2 0; leaf 7 3 6].
Example short_before_release :
  need (summarize handoff) 4 = 9 /\ ~ runs handoff 8 4 /\ runs handoff 9 4.
Proof. unfold handoff, summarize, need, leaf, join. simpl. lia. Qed.

Print Assumptions ordered_split.
Print Assumptions exact_runway.
Print Assumptions stop_with_grants.

Module Interruptible.
(* At each boundary the owner may have to stop for a sibling sync.
   Quote the surviving work there, not only after the final step. *)
Definition guard (p : segment * nat) :=
  let '(b, floor) := p in leaf (need b floor) (debit b) (give b).
Definition price steps := need (summarize (map guard steps)) 0.

Fixpoint payable (steps : list (segment * nat)) free : Prop :=
  match steps with
  | [] => True
  | (b, floor) :: rest =>
      let left := free - debit b + give b in
      peak b <= free /\ debit b <= free /\ floor <= left /\ payable rest left
  end.

Theorem every_stop steps free : price steps <= free <-> payable steps free.
Proof.
  unfold price. rewrite exact_runway.
  - revert free. induction steps as [|[b floor] rest IH]; intro free.
    + cbn [map runs payable]. lia.
    + cbn [map runs payable guard leaf peak debit give]. rewrite <- IH.
      unfold need. intuition lia.
  - apply Forall_forall. intros x I. apply in_map_iff in I as [[b f] [<- _]].
    cbn [guard leaf peak debit]. lia.
Qed.

(* Prices at the leaves already reflect the entire preceding history.
   A search can skip a passing left subtree and test the right at its
   actual balance. Internal returns can exceed the initial free space. *)
Theorem skip_prefix l r free :
  let a := summarize (map guard l) in
  price (l ++ r) <= free <->
    price l <= free /\ price r + debit a <= free + give a.
Proof.
  unfold price. rewrite map_app, ordered_split. unfold need. lia.
Qed.

(* A later release cannot repair a missed sync boundary. *)
Example last_alone_is_not_enough :
  runs [leaf 3 3 0; leaf 1 1 4] 5 5 /\
  ~ payable [(leaf 3 3 0, 3); (leaf 1 1 4, 5)] 5.
Proof. cbn. lia. Qed.

Print Assumptions every_stop.
Print Assumptions skip_prefix.
Print Assumptions last_alone_is_not_enough.
End Interruptible.

Module UnchangedGrant.
(* One raw member with unchanged selected file grants. A nonempty set of
   pending volume publications needs one shared file conversion window,
   not a copy per volume. Queue maintenance cannot convert the grant. *)
Definition writer_floor dirty backing grant cap volumes :=
  dirty + backing + (if volumes =? 0 then 0 else Nat.min grant cap).

Theorem no_return_admission free spent dirty backing grant cap volumes :
  spent + writer_floor dirty backing grant cap volumes <= free <->
  runs [leaf spent spent 0] free (writer_floor dirty backing grant cap volumes).
Proof. cbn. lia. Qed.

Theorem keeps_pending_volume free spent dirty backing grant cap volumes :
  0 < volumes ->
  spent + writer_floor dirty backing grant cap volumes <= free ->
  dirty + backing + Nat.min grant cap <= free - spent.
Proof.
  intros Live Fits. unfold writer_floor in Fits.
  assert (volumes <> 0) as Nonzero by lia.
  rewrite (proj2 (Nat.eqb_neq _ _) Nonzero) in Fits.
  lia.
Qed.

Example frame_price_alone_strands_a_volume :
  runs [leaf 2 2 0] 9 7 /\
  ~ runs [leaf 2 2 0] 9 (writer_floor 3 4 2 8 1) /\
  runs [leaf 2 2 0] 11 (writer_floor 3 4 2 8 2).
Proof. cbn. lia. Qed.

Print Assumptions no_return_admission.
Print Assumptions keeps_pending_volume.
Print Assumptions frame_price_alone_strands_a_volume.
End UnchangedGrant.

Module RawRetirement.
(* A settled raw deletion prefix appends on each member. Until later
   inventory selection, no tombstone, handoff, or queue row returns bytes.
   The member's successor cost excludes the held writer and grant floor. *)
Definition limit free successor held := free - successor - held.
Definition fits_member free successor held spent :=
  0 < spent /\ spent <= limit free successor held.

Theorem member_admission free successor held spent :
  fits_member free successor held spent <->
  0 < spent /\ spent + successor + held <= free.
Proof. unfold fits_member, limit. lia. Qed.

Theorem member_prefix free successor held spent prefix :
  fits_member free successor held spent -> prefix <= spent ->
  successor + held <= free - prefix.
Proof. rewrite member_admission. lia. Qed.

Definition fits left right successor_left successor_right held spent :=
  0 < spent /\ spent <= Nat.min (limit left successor_left held)
                                (limit right successor_right held).

Theorem mirror_admission left right sl sr held spent :
  fits left right sl sr held spent <->
  0 < spent /\ spent + sl + held <= left /\ spent + sr + held <= right.
Proof. unfold fits, limit. rewrite Nat.min_glb_iff. lia. Qed.

(* Applies to every prefix on each member, not only after both replicas
   finish. Failure recovery still owns any incomplete deletion witnesses. *)
Theorem every_prefix left right sl sr held spent prefix_left prefix_right :
  fits left right sl sr held spent ->
  prefix_left <= spent -> prefix_right <= spent ->
  sl + held <= left - prefix_left /\ sr + held <= right - prefix_right.
Proof. rewrite mirror_admission. lia. Qed.

Example short_member_cannot_borrow :
  ~ fits 20 9 2 2 6 2 /\ fits 20 10 2 2 6 2.
Proof. unfold fits, limit; cbn; lia. Qed.

(* A selected file grant is a promise even when no dirty writer exists.
   Optional maintenance cannot turn an append intent into grant credit. *)
Definition funded (dirty backing : nat) : bool :=
  negb (Nat.eqb dirty 0 && Nat.eqb backing 0).

Theorem grant_alone_requires_funding backing :
  0 < backing -> funded 0 backing = true.
Proof. destruct backing; intro H; [lia | reflexivity]. Qed.

Theorem no_claim_reclaim_does_not_spend_grant free successor backing spent prefix :
  fits_member free successor backing spent -> prefix <= spent ->
  backing <= free - prefix.
Proof. intros F P. pose proof (member_prefix _ _ _ _ _ F P). lia. Qed.

Example dirty_only_is_not_a_valid_gate :
  fits_member 25 0 0 4 /\ ~ fits_member 25 0 24 4.
Proof. rewrite !member_admission. lia. Qed.

Print Assumptions grant_alone_requires_funding.
Print Assumptions no_claim_reclaim_does_not_spend_grant.
Print Assumptions dirty_only_is_not_a_valid_gate.
Print Assumptions member_admission.
Print Assumptions member_prefix.
Print Assumptions mirror_admission.
Print Assumptions every_prefix.
Print Assumptions short_member_cannot_borrow.
End RawRetirement.

Module QueueHandoff.
(* A clean capacity refusal cannot publish a successor queue. Whether the
   caller sees deferral or NoSpace does not change the funded plan. *)
Inductive caller := Required | Maintenance.
Inductive reply := Published | Deferred | NoSpace | Uncertain.
Inductive publication := Selected | RefusedBeforeWrite | UnknownAfterWrite.
Definition report (c : caller) (p : publication) : reply :=
  match p with
  | Selected => Published
  | UnknownAfterWrite => Uncertain
  | RefusedBeforeWrite => match c with Required => NoSpace | Maintenance => Deferred end
  end.
Definition starts_handoff (r : reply) : bool :=
  match r with Published => true | _ => false end.

Theorem capacity_refusal_is_visible_only_to_required_callers :
  report Required RefusedBeforeWrite = NoSpace /\
  report Maintenance RefusedBeforeWrite = Deferred.
Proof. split; reflexivity. Qed.

Theorem no_handoff_without_selection c p :
  starts_handoff (report c p) = true <-> p = Selected.
Proof. destruct c, p; cbn; intuition discriminate. Qed.

Theorem uncertainty_is_not_deferral c : report c UnknownAfterWrite = Uncertain.
Proof. destruct c; reflexivity. Qed.

Print Assumptions capacity_refusal_is_visible_only_to_required_callers.
Print Assumptions no_handoff_without_selection.
Print Assumptions uncertainty_is_not_deferral.
End QueueHandoff.


Module Checkpoint.
(* One fixed preparation target. A round admits a bounded group, then
   services the target, including work invalidated by that group. A
   completed preparation is sealed against further invalidation. *)
Fixpoint ready (redo service rounds work : nat) : Prop :=
  match rounds with
  | 0 => work = 0
  | S k => work = 0 \/ forall lost done,
      lost <= redo -> service <= done -> ready redo service k (work + lost - done)
  end.

Lemma retained_progress redo service rounds work :
  ready redo service rounds work <-> work <= rounds * (service - redo).
Proof.
  revert work. induction rounds as [|k IH]; intro work; cbn [ready Nat.mul].
  - lia.
  - split.
    + intros [Z|All]; [subst work; apply Nat.le_0_l|].
      specialize (All redo service (Nat.le_refl _) (Nat.le_refl _)).
      apply IH in All. lia.
    + intro B. destruct work; [left; reflexivity|]. right.
      intros lost done L D. apply IH. nia.
Qed.

(* One space coordinate. Hold a uniform final plan even if the group
   stops early. No expected checkpoint return pays for a passing write. *)
Definition window plan after free cost redo service rounds work :=
  ready redo service rounds work /\
  forall spent, spent <= rounds * cost ->
    spent <= free /\ runs plan (free - spent) after.

Theorem window_exact plan after free cost redo service rounds work :
  Forall (fun b => debit b <= peak b) plan ->
  (window plan after free cost redo service rounds work <->
   work <= rounds * (service - redo) /\
   rounds * cost + need (summarize plan) after <= free).
Proof.
  intro Valid. unfold window. rewrite retained_progress. split.
  - intros [W All]. split; [exact W|].
    destruct (All _ (Nat.le_refl _)) as [S R].
    rewrite <- (exact_runway _ _ _ Valid) in R. lia.
  - intros [W F]. split; [exact W|]. intros spent B.
    rewrite <- (exact_runway _ _ _ Valid). lia.
Qed.

(* Seven units remain. Five serviced minus two invalidated per round
   needs three rounds; room for two is not enough. *)
Example not_gross_service :
  ~ window handoff 4 13 2 2 5 2 7 /\
  ~ window handoff 4 13 2 2 5 3 7 /\
    window handoff 4 15 2 2 5 3 7.
Proof.
  assert (V : Forall (fun b => debit b <= peak b) handoff) by
    (unfold handoff; repeat constructor).
  rewrite !window_exact by exact V. vm_compute. intuition lia.
Qed.
Print Assumptions window_exact.
Print Assumptions not_gross_service.
End Checkpoint.

Module AlignedReturn.
(* One member, after excluding pins and other reservations. Each disjoint
   aligned group has k cells. A small request can use any free cell; a
   large one requires a whole group. Counts come from verified masks. *)
Section Groups.
Variable k : nat.
Fixpoint cells (xs : list nat) :=
  match xs with [] => 0 | n :: rest => n + cells rest end.
Fixpoint whole (xs : list nat) :=
  match xs with
  | [] => 0
  | n :: rest => if n =? k then S (whole rest) else whole rest
  end.

Inductive fits : list nat -> nat -> nat -> Prop :=
| empty : fits [] 0 0
| split n xs used small large :
    used <= n -> fits xs small large -> fits (n :: xs) (used + small) large
| take xs small large :
    fits xs small large -> fits (k :: xs) small (S large).

Lemma covered xs : k * whole xs <= cells xs.
Proof.
  induction xs as [|n xs IH]; cbn [cells whole].
  - rewrite Nat.mul_0_r. lia.
  - destruct (n =? k) eqn:E; [apply Nat.eqb_eq in E; rewrite Nat.mul_succ_r|]; lia.
Qed.

(* Reserve a complete group whenever a large request is still owed.
   Otherwise use as many cells here as possible for small requests. *)
Theorem exact xs small large :
  fits xs small large <->
  large <= whole xs /\ small + k * large <= cells xs.
Proof.
  split.
  - intro F. induction F; cbn [cells whole].
    + rewrite Nat.mul_0_r. lia.
    + destruct (n =? k); lia.
    + rewrite Nat.eqb_refl, Nat.mul_succ_r. lia.
  - revert small large. induction xs as [|n xs IH]; intros small large.
    + cbn [cells whole]. intros [L C]. assert (large = 0) by lia.
      assert (small = 0) by lia. subst. constructor.
    + cbn [cells whole]. destruct (n =? k) eqn:E.
      * apply Nat.eqb_eq in E. subst n. destruct large as [|large].
        -- rewrite Nat.mul_0_r. intros [_ C].
           replace small with (Nat.min k small + (small - k)) by lia.
           apply split; [lia|]. apply IH. rewrite Nat.mul_0_r. lia.
        -- rewrite Nat.mul_succ_r. intros [L C]. apply take, IH. lia.
      * intros [L C].
        pose proof (Nat.le_trans _ _ _ (Nat.mul_le_mono_l _ _ k L) (covered xs)).
        replace small with (Nat.min n small + (small - n)) by lia.
        apply split; [lia|]. apply IH. lia.
Qed.

(* In either arrival order, taking a cell from a partial group preserves every
   feasible remainder. Opening a full group also needs one spare group. *)
Theorem spend_small n xs small large : 0 < n -> n <= k ->
  fits (n :: xs) (S small) large ->
  (fits (pred n :: xs) small large <-> n < k \/ large < whole (n :: xs)).
Proof.
  intros P B. rewrite !exact. cbn [cells whole].
  rewrite (proj2 (Nat.eqb_neq (pred n) k)) by lia.
  destruct (n =? k) eqn:E; [apply Nat.eqb_eq in E|apply Nat.eqb_neq in E]; lia.
Qed.
End Groups.
Print Assumptions exact.
Print Assumptions spend_small.
End AlignedReturn.
