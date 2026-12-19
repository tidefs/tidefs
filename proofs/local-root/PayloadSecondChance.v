(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith Lia Bool.
Import ListNotations.

(* Queue order is oldest first. An entry models one retained, charged
   copy. Chances never select bytes or substitute for validation. *)
Definition entry := (nat * nat)%type. (* weight, chances *)
Definition hit (chances : nat) := Nat.min 2 (S chances).
Theorem repeated_hits_are_bounded : forall c, hit (hit c) = 2.
Proof. unfold hit. intros. lia. Qed.
Definition weight (xs : list entry) := fold_right (fun x n => fst x + n) 0 xs.

Lemma rotate_weight : forall xs n c, weight (xs ++ [(n, c)]) = n + weight xs.
Proof.
  induction xs as [|[a used] xs IH]; intros n c; simpl in *; [lia|].
  change (a + weight (xs ++ [(n, c)]) = n + (a + weight xs)).
  rewrite IH. lia.
Qed.

(* With fuel twice the queue length, each retained entry can move to
   the back at most twice. Each move consumes one chance. *)
Fixpoint victim (fuel : nat) (xs : list entry) : option (nat * list entry) :=
  match xs with
  | [] => None
  | (n, used) :: tail =>
    match fuel, used with
    | S fuel', S rest => victim fuel' (tail ++ [(n, rest)])
    | _, _ => Some (n, tail)
    end
  end.

Theorem second_chance_preserves_other_charge : forall fuel xs n tail,
  victim fuel xs = Some (n, tail) -> weight xs = n + weight tail.
Proof.
  induction fuel as [|fuel IH]; intros [|[a used] xs] n tail H; simpl in H;
    try discriminate; try (inversion H; reflexivity).
  destruct used.
  - inversion H; reflexivity.
  - specialize (IH _ _ _ H). rewrite rotate_weight in IH. exact IH.
Qed.

Theorem referenced_head_yields_to_unreferenced_successor : forall a b xs,
  victim (S (S (length xs))) ((a, 1) :: (b, 0) :: xs) =
  Some (b, xs ++ [(a, 0)]).
Proof. reflexivity. Qed.

Theorem nonempty_queue_can_evict : forall fuel x xs,
  exists n tail, victim fuel (x :: xs) = Some (n, tail).
Proof.
  induction fuel; intros [a used] xs; simpl.
  - eauto.
  - destruct used; [eauto | destruct xs; apply IHfuel].
Qed.

Print Assumptions second_chance_preserves_other_charge.
Print Assumptions referenced_head_yields_to_unreferenced_successor.
Print Assumptions nonempty_queue_can_evict.

Fixpoint chances (xs : list entry) :=
  match xs with [] => 0 | (_, c) :: tail => c + chances tail end.

Lemma spend_one_chance a c xs :
  S (chances (xs ++ [(a, c)])) = chances ((a, S c) :: xs).
Proof. induction xs as [|[b d] xs IH]; simpl in *; lia. Qed.

Theorem no_fuel_fallback_needed fuel xs :
  chances xs <= fuel -> victim fuel xs = victim (S fuel) xs.
Proof.
  revert xs. induction fuel; intros [|[a [|c]] xs] Remaining; try reflexivity.
  - simpl in Remaining. lia.
  - change (victim fuel (xs ++ [(a,c)]) = victim (S fuel) (xs ++ [(a,c)])).
    apply IHfuel. rewrite <- spend_one_chance in Remaining. now apply Nat.succ_le_mono.
Qed.

Theorem two_turns_cover_all_chances xs :
  Forall (fun e : entry => snd e <= 2) xs -> chances xs <= 2 * length xs.
Proof. intro H. induction H as [|[a c] xs Bound _ IH]; simpl in *; lia. Qed.

Theorem frequent_survives_once_then_ages a b :
  victim 4 [(a, 2); (b, 1)] = Some (b, [(a, 0)]).
Proof. reflexivity. Qed.
Print Assumptions repeated_hits_are_bounded.
Print Assumptions no_fuel_fallback_needed.
Print Assumptions two_turns_cover_all_chances.
Print Assumptions frequent_survives_once_then_ages.

(* The reporter counts a queued copy's payload bytes once, including
   both halves of a paired entry. Table charge is a separate gauge. *)
Definition at_chance (level : nat) (xs : list entry) :=
  weight (filter (fun e => snd e =? level) xs).

Theorem chance_bytes_partition_payload xs :
  Forall (fun e : entry => snd e <= 2) xs ->
  at_chance 0 xs + at_chance 1 xs + at_chance 2 xs = weight xs.
Proof.
  intro H. unfold at_chance. induction H as [|[n c] xs Bound _ IH].
  - reflexivity.
  - destruct c as [|[|[|c]]]; simpl in *; lia.
Qed.

Theorem chance_bytes_add_across_mounts level xs ys :
  at_chance level (xs ++ ys) = at_chance level xs + at_chance level ys.
Proof.
  unfold at_chance. induction xs as [|[n c] xs IH]; [reflexivity|].
  simpl. destruct (c =? level); simpl; [rewrite IH, Nat.add_assoc|apply IH].
  reflexivity.
Qed.
Print Assumptions chance_bytes_partition_payload.
Print Assumptions chance_bytes_add_across_mounts.

(* On a full mounted cache of two-chance entries, count bypasses until
   the next resident removal. The normal admission path still checks
   credit. A bypass records no evidence of governor refusal. *)
Local Open Scope bool_scope.
Definition skip_cold (limit skipped : nat) (repeat_request : bool) :=
  (skipped <? limit) && negb repeat_request.
Definition scan_step (xs : list entry) skipped repeat_request :=
  if skip_cold (length xs) skipped repeat_request
  then Some (xs, S skipped) else None.
Theorem cold_skip_preserves_queue xs skipped again ys n :
  scan_step xs skipped again = Some (ys,n) ->
  xs = ys /\ weight xs = weight ys /\ n = S skipped /\ n <= length xs.
Proof.
  unfold scan_step, skip_cold. destruct ((skipped <? length xs) && negb again) eqn:E;
    [|discriminate]. apply Bool.andb_true_iff in E as [H _].
  apply Nat.ltb_lt in H. intro K. inversion K. subst. repeat split; lia.
Qed.
Theorem cold_scan_ends xs skipped again : length xs <= skipped ->
  scan_step xs skipped again = None.
Proof.
  intro H. unfold scan_step, skip_cold. now rewrite (proj2 (Nat.ltb_ge _ _) H).
Qed.
Theorem repeated_candidate_can_compete xs skipped : scan_step xs skipped true = None.
Proof. unfold scan_step, skip_cold. now destruct (skipped <? length xs). Qed.
Print Assumptions cold_skip_preserves_queue.
Print Assumptions cold_scan_ends.
Print Assumptions repeated_candidate_can_compete.

(* Activity is (refused fills, scan bypasses). The two counters saturate
   separately on a sample and when adding retired or active mounts. *)
Definition merge_refusals cap (left right : nat * nat) :=
  (Nat.min cap (fst left + fst right), Nat.min cap (snd left + snd right)).
Definition refusal_event (bypass : bool) := (1, if bypass then 1 else 0).
Theorem scan_bypasses_are_refusals cap a b c d : b <= a -> d <= c ->
  let counts := merge_refusals cap (a,b) (c,d) in snd counts <= fst counts.
Proof. unfold merge_refusals. simpl. lia. Qed.
Theorem ordinary_refusal_preserves_bypasses cap a b : b <= cap ->
  snd (merge_refusals cap (a,b) (refusal_event false)) = b.
Proof. unfold merge_refusals, refusal_event. simpl. lia. Qed.
Theorem scan_bypass_counts_once cap a b :
  merge_refusals cap (a,b) (refusal_event true) =
  (Nat.min cap (a+1), Nat.min cap (b+1)).
Proof. reflexivity. Qed.
Print Assumptions scan_bypasses_are_refusals.
Print Assumptions ordinary_refusal_preserves_bypasses.
Print Assumptions scan_bypass_counts_once.

(* Report the candidate payload width only on the scan refusal. Neither
   the resident charge nor the request length enters this sum. *)
Definition add_bypass_bytes cap total (bypass : bool) width :=
  Nat.min cap (total + if bypass then width else 0).
Theorem ordinary_refusal_preserves_bypass_bytes cap total width : total <= cap ->
  add_bypass_bytes cap total false width = total.
Proof. unfold add_bypass_bytes. lia. Qed.
Theorem scan_bypass_counts_payload_width cap total width :
  add_bypass_bytes cap total true width = Nat.min cap (total + width).
Proof. reflexivity. Qed.
Theorem retired_bypass_bytes_preserve_pool_total cap retired child active :
  Nat.min cap (Nat.min cap (retired + child) + active) =
  Nat.min cap (retired + Nat.min cap (child + active)).
Proof. lia. Qed.
Print Assumptions ordinary_refusal_preserves_bypass_bytes.
Print Assumptions scan_bypass_counts_payload_width.
Print Assumptions retired_bypass_bytes_preserve_pool_total.

(* Account for entry storage on invalidation, not table capacity or pressure
   victims. An inode without an entry contributes no bytes; a fence clears
   the entries still present. *)
Definition invalidated_entry_bytes cap total (removed : list entry) :=
  Nat.min cap (total + weight removed).

Theorem no_entry_preserves_invalidated_bytes cap total : total <= cap ->
  invalidated_entry_bytes cap total [] = total.
Proof. unfold invalidated_entry_bytes. simpl. lia. Qed.

Theorem invalidation_then_fence_counts_disjoint_entries cap total n c rest :
  invalidated_entry_bytes cap (invalidated_entry_bytes cap total [(n, c)]) rest =
  invalidated_entry_bytes cap total ((n, c) :: rest).
Proof. unfold invalidated_entry_bytes. simpl. lia. Qed.

Theorem retired_invalidation_preserves_pool_total cap retired child active :
  Nat.min cap (Nat.min cap (retired + child) + active) =
  Nat.min cap (retired + Nat.min cap (child + active)).
Proof. apply retired_bypass_bytes_preserve_pool_total. Qed.

Print Assumptions no_entry_preserves_invalidated_bytes.
Print Assumptions invalidation_then_fence_counts_disjoint_entries.
Print Assumptions retired_invalidation_preserves_pool_total.

(* The ordinary refill asks only for the growth after local replacement.
   A subsequent sibling grant does not erase the refused local request. *)
Definition denied_refill_growth cap total (denied : bool) before after :=
  Nat.min cap (total + if denied then after - before else 0).
Theorem no_denied_growth_without_local_refusal cap total before after : total <= cap ->
  denied_refill_growth cap total false before after = total.
Proof. unfold denied_refill_growth. lia. Qed.
Theorem denied_refill_counts_net_growth cap total retained local_victims added :
  local_victims <= retained ->
  denied_refill_growth cap total true retained (retained - local_victims + added) =
  Nat.min cap (total + (added - local_victims)).
Proof. unfold denied_refill_growth. intros; lia. Qed.
Print Assumptions no_denied_growth_without_local_refusal.
Print Assumptions denied_refill_counts_net_growth.

(* Whole-file scan protection starts after pricing the funded tables
   and the copy. The queue length, not the configured entry maximum,
   bounds the number of skipped fills in the same resident set. *)
Definition pressured_scan (xs : list entry) slots limit tables bytes skipped again :=
  if ((slots <=? length xs) || (limit <? weight xs + tables + bytes))%bool
  then scan_step xs skipped again else None.
Theorem spare_room_admits_normally xs slots limit tables bytes skipped again :
  length xs < slots -> weight xs + tables + bytes <= limit ->
  pressured_scan xs slots limit tables bytes skipped again = None.
Proof.
  intros L W. unfold pressured_scan.
  now rewrite (proj2 (Nat.leb_gt _ _) L), (proj2 (Nat.ltb_ge _ _) W).
Qed.
Theorem byte_pressure_uses_resident_count xs slots limit tables bytes skipped :
  limit < weight xs + tables + bytes -> skipped < length xs ->
  pressured_scan xs slots limit tables bytes skipped false = Some (xs, S skipped).
Proof.
  intros W L. unfold pressured_scan, scan_step, skip_cold.
  now rewrite (proj2 (Nat.ltb_lt _ _) W), Bool.orb_true_r, (proj2 (Nat.ltb_lt _ _) L).
Qed.
Theorem scan_ends_at_resident_count xs slots limit tables bytes skipped again :
  length xs <= skipped -> pressured_scan xs slots limit tables bytes skipped again = None.
Proof.
  intro H. unfold pressured_scan. rewrite (cold_scan_ends xs skipped again H).
  now destruct ((_ <=? _) || (_ <? _))%bool.
Qed.
Print Assumptions spare_room_admits_normally.
Print Assumptions byte_pressure_uses_resident_count.
Print Assumptions scan_ends_at_resident_count.

(* At the entry limit, charge the leading two-chance run only for its
   excess over the next run. Stopping at a tie gives the same result. *)
Definition mixed_allowance hot following := hot - following.
Theorem mixed_stops_at_tie hot following :
  mixed_allowance hot (Nat.min hot following) = mixed_allowance hot following.
Proof. unfold mixed_allowance. lia. Qed.
Theorem mixed_reserves_turnover hot following :
  mixed_allowance hot following + 2 * Nat.min hot following <= hot + following.
Proof. unfold mixed_allowance. lia. Qed.
Theorem mixed_cold_head_admits following : mixed_allowance 0 following = 0.
Proof. reflexivity. Qed.
Theorem mixed_same_as_full hot : mixed_allowance hot 0 = hot.
Proof. unfold mixed_allowance. lia. Qed.
Theorem mixed_skips_are_bounded hot following remaining skipped :
  remaining + skipped = mixed_allowance hot following -> 0 < remaining ->
  (remaining - 1) + S skipped = mixed_allowance hot following /\ S skipped <= hot.
Proof. unfold mixed_allowance. lia. Qed.
Print Assumptions mixed_stops_at_tie.
Print Assumptions mixed_reserves_turnover.
Print Assumptions mixed_cold_head_admits.
Print Assumptions mixed_same_as_full.
Print Assumptions mixed_skips_are_bounded.

(* The clock has already chosen the victim and spent the chances.
   Reorder only the suffix [recent fills; aged survivors]. *)
From Stdlib Require Import Sorting.Permutation.
Definition after_turn (rest recent aged : list entry) := rest ++ aged ++ recent.
Theorem turn_same_entries rest recent aged :
  Permutation (rest ++ recent ++ aged) (after_turn rest recent aged).
Proof. unfold after_turn. apply Permutation_app_head, Permutation_app_comm. Qed.
Lemma turn_preserves_totals xs ys : Permutation xs ys ->
  weight xs = weight ys /\ chances xs = chances ys.
Proof.
  intro H. induction H as [|[a b] xs ys _ IH|[a b] [c d] xs|xs ys zs _ IH _ J];
    simpl in *; lia.
Qed.
Theorem turn_same_charge_and_chances rest recent aged :
  weight (rest ++ recent ++ aged) = weight (after_turn rest recent aged) /\
  chances (rest ++ recent ++ aged) = chances (after_turn rest recent aged).
Proof. apply turn_preserves_totals, turn_same_entries. Qed.
Theorem turn_keeps_fills_last rest recent aged fresh :
  after_turn rest recent aged ++ [fresh] = (rest ++ aged) ++ (recent ++ [fresh]).
Proof. unfold after_turn. now rewrite !app_assoc. Qed.
Print Assumptions turn_same_entries.
Print Assumptions turn_same_charge_and_chances.
Print Assumptions turn_keeps_fills_last.

(* An optional slot consumes a return bit, never sibling credit.
   Failure leaves the existing queue for ordinary replacement. *)
Definition returning_slot (seen cold : bool) (n before after local spare : nat) :=
  if seen && cold && (256 <=? n) && (n <? 1024) && (after <=? local)
          && (after - before <=? spare)
  then Some (S n, after, false) else None.
Theorem returning_slot_needs_evidence cold n before after local spare :
  returning_slot false cold n before after local spare = None.
Proof. reflexivity. Qed.
Theorem returning_slot_bounded seen cold n before after local spare count paid bit :
  returning_slot seen cold n before after local spare = Some (count, paid, bit) ->
  seen = true /\ cold = true /\ count = S n /\ 256 < count <= 1024 /\
  paid = after /\ paid <= local /\ paid <= before + spare /\ bit = false.
Proof.
  unfold returning_slot. destruct (_ && _) eqn:E; [|discriminate].
  repeat rewrite andb_true_iff in E. repeat rewrite Nat.leb_le in E.
  rewrite Nat.ltb_lt in E. intro H. inversion H; subst. intuition lia.
Qed.
Theorem returning_slot_denied_without_spare seen cold n before after local spare :
  before + spare < after -> returning_slot seen cold n before after local spare = None.
Proof.
  intro H. assert (L : spare < after - before) by lia.
  unfold returning_slot. rewrite (proj2 (Nat.leb_gt _ _) L), andb_false_r; reflexivity.
Qed.
Print Assumptions returning_slot_needs_evidence.
Print Assumptions returning_slot_bounded.
Print Assumptions returning_slot_denied_without_spare.

Definition after_cold_run (displaced : nat) seen cold n before after local spare :=
  returning_slot (seen && (256 <=? displaced)) cold n before after local spare.
Theorem short_cold_run_preserves_bound displaced seen cold n before after local spare :
  displaced < 256 -> after_cold_run displaced seen cold n before after local spare = None.
Proof.
  intro H. unfold after_cold_run. rewrite (proj2 (Nat.leb_gt _ _) H), andb_false_r.
  apply returning_slot_needs_evidence.
Qed.
Theorem full_cold_run_keeps_credit_check seen cold n before after local spare :
  after_cold_run 256 seen cold n before after local spare =
  returning_slot seen cold n before after local spare.
Proof. unfold after_cold_run. now rewrite Nat.leb_refl, andb_true_r. Qed.
Print Assumptions short_cold_run_preserves_bound.
Print Assumptions full_cold_run_keeps_credit_check.

(* One optional-slot decision precedes the ordinary fill accounting.
   None is ineligible; a fallback does not decide the refill result. *)
Definition slot_event (decision : option bool) : nat * nat :=
  match decision with None => (0,0) | Some true => (1,0) | Some false => (0,1) end.
Definition sum_slots cap (left right : nat * nat) :=
  (Nat.min cap (fst left + fst right), Nat.min cap (snd left + snd right)).
Theorem slot_decisions_exclusive funded :
  fst (slot_event (Some funded)) + snd (slot_event (Some funded)) = 1.
Proof. now destruct funded. Qed.
Theorem no_slot_attempt_unchanged cap a b : a <= cap -> b <= cap ->
  sum_slots cap (a,b) (slot_event None) = (a,b).
Proof. unfold sum_slots. simpl. intros. f_equal; lia. Qed.
Theorem slot_merge_preserves_fill_bound cap a b c d f g :
  a <= f -> c <= g -> fst (sum_slots cap (a,b) (c,d)) <= Nat.min cap (f + g).
Proof. unfold sum_slots. simpl. lia. Qed.
Definition slot_refill (funded accepted : bool) :=
  (slot_event (Some funded), if funded || accepted then (1,0) else (0,1)).
Theorem slot_fallback_without_refusal : slot_refill false true = ((0,1),(1,0)).
Proof. reflexivity. Qed.
Print Assumptions slot_decisions_exclusive.
Print Assumptions no_slot_attempt_unchanged.
Print Assumptions slot_merge_preserves_fill_bound.
Print Assumptions slot_fallback_without_refusal.

(* One tagged group. The bitmap has one Boolean per inode. Replacement
   of a different tag discards all the remaining set bits, not one event
   per group. Returns, invalidations and resets do not record victims. *)
Definition file_history_losses old incoming (bits : list bool) :=
  if Nat.eqb old incoming then 0 else length (filter (fun b => b) bits).
Theorem same_group_preserves_history tag bits : file_history_losses tag tag bits = 0.
Proof. unfold file_history_losses. now rewrite Nat.eqb_refl. Qed.
Theorem replacement_counts_pending old incoming bits : old <> incoming ->
  file_history_losses old incoming bits = count_occ Bool.bool_dec bits true.
Proof.
  intro H. unfold file_history_losses. rewrite (proj2 (Nat.eqb_neq _ _) H).
  induction bits as [|[|] rest IH]; simpl; congruence.
Qed.
Theorem history_loss_merge cap left right delta :
  Nat.min cap (left + Nat.min cap (right + delta)) = Nat.min cap (left + right + delta).
Proof. lia. Qed.
Print Assumptions same_group_preserves_history.
Print Assumptions replacement_counts_pending.
Print Assumptions history_loss_merge.

(* An empty group has no live bits. For a new tag, the most recently
   remembered live group survives even when both slots were occupied. *)
Definition pair_survivor (recent older incoming : nat) (live : bool) :=
  if Nat.eqb recent incoming then older
  else if Nat.eqb older incoming || live then recent else older.
Theorem pair_preserves_other_tag recent older incoming live :
  recent <> incoming -> live = true -> pair_survivor recent older incoming live = recent.
Proof.
  intros H ->. unfold pair_survivor. rewrite (proj2 (Nat.eqb_neq _ _) H).
  now rewrite orb_true_r.
Qed.
Theorem pair_reuses_empty_front recent older incoming : older <> incoming ->
  pair_survivor recent older incoming false = older.
Proof.
  intro H. unfold pair_survivor. rewrite (proj2 (Nat.eqb_neq _ _) H).
  now destruct (recent =? incoming).
Qed.
Theorem pair_keeps_two_tags a b : a <> b ->
  pair_survivor a b b true = a /\ pair_survivor a b a true = b.
Proof.
  intro H. split; [now apply pair_preserves_other_tag|].
  unfold pair_survivor. now rewrite Nat.eqb_refl.
Qed.
Theorem two_slots_cover_cold_run x y z :
  x <= y -> y <= z -> z < x + 768 ->
  x / 64 mod 8 = y / 64 mod 8 -> y / 64 mod 8 = z / 64 mod 8 ->
  x / 64 = y / 64 \/ y / 64 = z / 64.
Proof.
  pose proof (Nat.div_mod x 64 ltac:(lia)).
  pose proof (Nat.div_mod y 64 ltac:(lia)).
  pose proof (Nat.div_mod z 64 ltac:(lia)).
  pose proof (Nat.mod_upper_bound x 64 ltac:(lia)).
  pose proof (Nat.mod_upper_bound y 64 ltac:(lia)).
  pose proof (Nat.mod_upper_bound z 64 ltac:(lia)).
  pose proof (Nat.div_mod (x / 64) 8 ltac:(lia)).
  pose proof (Nat.div_mod (y / 64) 8 ltac:(lia)).
  pose proof (Nat.div_mod (z / 64) 8 ltac:(lia)).
  lia.
Qed.
Print Assumptions pair_preserves_other_tag.
Print Assumptions pair_reuses_empty_front.
Print Assumptions pair_keeps_two_tags.
Print Assumptions two_slots_cover_cold_run.
