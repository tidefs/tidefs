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
