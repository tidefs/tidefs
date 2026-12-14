(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.

(* The members and admitted receipt inventory do not change while the
   exclusive Pool owner publishes new marker copies. The marker authority
   has been authenticated before this transition. `Some n` denotes a synced,
   verified copy for that member and Pool; None provides no authority. *)
Definition uniform (copies : list (option nat)) (n : nat) : Prop :=
  copies <> nil /\ Forall (eq (Some n)) copies.
Definition inventory_within (ceiling : nat) (receipts : list nat) : Prop :=
  Forall (fun g => 0 < g /\ g <= ceiling) receipts.

Inductive live_authority : Type :=
  | Ready (ceiling : nat)
  | Pending (old proposed : nat).

Definition reservation_result old proposed writes_synced copies :=
  if writes_synced && negb (Nat.eqb (length copies) 0)
     && forallb (fun c => match c with Some n => n =? proposed | None => false end) copies
  then Ready proposed else Pending old proposed.

Definition may_stage state first count :=
  match state with
  | Ready ceiling => (0 <? first) && (0 <? count) && (first + count - 1 <=? ceiling)
  | Pending _ _ => false
  end.

Lemma complete_reservation_verifies_every_copy old proposed synced copies :
  reservation_result old proposed synced copies = Ready proposed ->
  synced = true /\ uniform copies proposed.
Proof.
  unfold reservation_result, uniform.
  destruct (_ && _) eqn:E; [intros _|discriminate].
  apply andb_true_iff in E as [E H]; apply andb_true_iff in E as [Hs L].
  split; [exact Hs|]. split.
  - intro N. subst copies. discriminate.
  - apply Forall_forall. intros c C. apply forallb_forall with (x:=c) in H; [|exact C].
    destruct c as [n|]; [|discriminate]. apply Nat.eqb_eq in H. now subst n.
Qed.

Theorem same_roster_extension_keeps_inventory old proposed synced copies receipts :
  old <= proposed -> inventory_within old receipts ->
  reservation_result old proposed synced copies = Ready proposed ->
  uniform copies proposed /\ inventory_within proposed receipts.
Proof.
  intros Bound Prior ReadyResult; split.
  - now apply complete_reservation_verifies_every_copy in ReadyResult as [_ ?].
  - unfold inventory_within in *. rewrite Forall_forall in *. intros g G.
    specialize (Prior g G). lia.
Qed.

Theorem pending_reservation_never_stages old proposed first count :
  may_stage (Pending old proposed) first count = false.
Proof. reflexivity. Qed.

Theorem allocated_batch_fits ceiling first count index :
  may_stage (Ready ceiling) first count = true -> index < count ->
  0 < first + index /\ first + index <= ceiling.
Proof.
  cbn [may_stage]. intros E I. apply andb_true_iff in E as [E Max].
  apply andb_true_iff in E as [First Count]. apply Nat.ltb_lt in First, Count.
  apply Nat.leb_le in Max. lia.
Qed.

(* No writable reopen obtains authority by choosing one marker from a split
   roster, even if both values are individually well-formed. Open still has
   to independently validate the inventory against the converged ceiling. *)
Theorem split_reservation_refuses_writable_reopen old proposed copies :
  old <> proposed -> In (Some old) copies -> In (Some proposed) copies ->
  forall n, ~ uniform copies n.
Proof.
  unfold uniform. intros Different Old New n [_ E]. rewrite Forall_forall in E.
  pose proof (E _ Old); pose proof (E _ New); congruence.
Qed.

(* One shared prepare owns the Pool from ceiling observation to append.
   Planning reads neither replace the roster nor spend a generation. Every
   input could need a receipt, and the selecting root needs one more. *)
Theorem shared_prepare_fits_existing_ceiling ceiling first inputs absent :
  0 < first -> absent <= inputs -> first + inputs <= ceiling ->
  may_stage (Ready ceiling) first (S absent) = true.
Proof.
  intros First Absent Bound. cbn [may_stage].
  apply andb_true_iff; split.
  - apply andb_true_iff; split; apply Nat.ltb_lt; lia.
  - apply Nat.leb_le; lia.
Qed.

(* A preflight observation is not reusable across a change of authority.
   Nor does an append plan stand in for the publisher's final observation. *)
Definition shared_prepare observed ceiling first inputs : bool :=
  match observed with
  | Some n => (n =? ceiling) && may_stage (Ready n) first (S inputs)
  | None => false
  end.

Theorem shared_prepare_requires_observed_ceiling observed ceiling first inputs :
  shared_prepare observed ceiling first inputs = true -> observed = Some ceiling.
Proof.
  destruct observed as [n|]; cbn [shared_prepare]; [|discriminate].
  intro H. apply andb_true_iff in H as [Same _].
  apply Nat.eqb_eq in Same. now subst n.
Qed.

Print Assumptions shared_prepare_fits_existing_ceiling.
Print Assumptions shared_prepare_requires_observed_ceiling.

(* Only the current, verified marker is import authority. The older
   sequence numbers are retained solely for independently held births. *)
Definition project_marker_history (selected : nat) (held : nat -> bool)
    (history : list nat) : list nat :=
  filter (fun birth => (birth =? selected) || held birth) history.

Theorem projected_receipt_ceiling_preserves_selection selected held history :
  In selected history -> In selected (project_marker_history selected held history).
Proof. intro H. apply filter_In. split; [exact H|now rewrite Nat.eqb_refl]. Qed.

Theorem projected_receipt_ceiling_preserves_held_birth selected held history birth :
  In birth history -> held birth = true ->
  In birth (project_marker_history selected held history).
Proof. intros H Keep. apply filter_In. split; [exact H|now rewrite Keep, orb_true_r]. Qed.

Theorem projected_receipt_ceiling_omits_only_unheld_predecessors
    selected held history birth :
  In birth history -> ~ In birth (project_marker_history selected held history) ->
  birth <> selected /\ held birth = false.
Proof.
  intros H Gone. split.
  - intro Same. subst birth. apply Gone. now apply projected_receipt_ceiling_preserves_selection.
  - destruct (held birth) eqn:Keep; [|reflexivity].
    exfalso. apply Gone. now apply projected_receipt_ceiling_preserves_held_birth.
Qed.

Print Assumptions projected_receipt_ceiling_preserves_selection.
Print Assumptions projected_receipt_ceiling_preserves_held_birth.
Print Assumptions projected_receipt_ceiling_omits_only_unheld_predecessors.

(* Split recovery is restricted to verified ordinary mirrors. An exact older
   marker on the high member must name the low member's current ceiling.
   Check the entire receipt inventory against that low ceiling, not the high
   one: a split is never permission to accept a receipt issued above it.
   The higher marker must still be the exact raw append tail on its member.
   The data-root selection and Store replay rules are unchanged. *)
Definition recoverable_ceiling_split (old high reserve max_batch : nat)
    (high_parent : option nat) (high_at_tail : bool) (highest_receipt : nat) : bool :=
  match high_parent with
  | Some parent => (parent =? old) && (0 <? reserve) &&
      (old + reserve <=? high) && (high <? old + reserve + max_batch) &&
      high_at_tail && (highest_receipt <=? old)
  | None => false
  end.

Theorem ceiling_split_never_licenses_receipts_above_old old high reserve batch parent tail highest :
  recoverable_ceiling_split old high reserve batch parent tail highest = true ->
  parent = Some old /\ tail = true /\ old < high /\ highest <= old.
Proof.
  destruct parent as [prior|]; simpl; [|discriminate].
  intro R. repeat rewrite andb_true_iff in R.
  destruct R as [[[[[P S] H] _] T] C].
  apply Nat.eqb_eq in P. apply Nat.ltb_lt in S. apply Nat.leb_le in H, C.
  subst prior tail. repeat split; try lia.
Qed.

(* While repairing, only the low copy can change. A cut leaves an accepted
   split to retry, an unreadable copy to refuse, or two high copies. In the
   last case reopen skips every generation in either observed reservation. *)
Inductive ceiling_copy := OldCeiling | HighCeiling | MissingCeiling.
Definition recover_ceiling low_verified old high :=
  match low_verified with
  | OldCeiling => Pending old high
  | HighCeiling => Ready high
  | MissingCeiling => Pending old high
  end.

Theorem interrupted_repair_cannot_reuse_burned_generation low old high first count i :
  first = S high ->
  may_stage (recover_ceiling low old high) first count = true ->
  i < count -> low = HighCeiling /\ high < first + i.
Proof. intros F H I. destruct low; try discriminate. split; [reflexivity|lia]. Qed.

Print Assumptions ceiling_split_never_licenses_receipts_above_old.
Print Assumptions interrupted_repair_cannot_reuse_burned_generation.

(* An admitted plain mirror holds both open descriptions and excludes other
   writers. Raw replay writes neither member. The authenticated marker and
   receipt observation at writable open is therefore the same observation
   the separate read-only preflight would have made. This is a refinement
   assumption, not true for an unheld path or mutating replay. *)
Definition mirror_open_checked (observed : option (nat * option nat))
    inventory_valid deletions_valid (verified_low_copy : ceiling_copy) :=
  match observed with
  | Some (old, None) => if inventory_valid then Some (Ready old) else None
  | Some (old, Some high) =>
      if inventory_valid && deletions_valid
      then Some (recover_ceiling verified_low_copy old high) else None
  | None => None
  end.

Definition mirror_open_with_preflight consulted current inventory_valid
    deletions_valid verified_low_copy :=
  match consulted, current with
  | Some (seen, None), Some (old, None) =>
      if seen =? old
      then mirror_open_checked current inventory_valid deletions_valid verified_low_copy else None
  | Some (seen, Some proposed), Some (old, Some high) =>
      if (seen =? old) && (proposed =? high)
      then mirror_open_checked current inventory_valid deletions_valid verified_low_copy else None
  | _, _ => None
  end.

Theorem one_held_mirror_observation_matches_repeated_preflight consulted current
    inventory_valid deletions_valid verified_low_copy :
  consulted = current ->
  mirror_open_with_preflight consulted current inventory_valid deletions_valid verified_low_copy =
  mirror_open_checked current inventory_valid deletions_valid verified_low_copy.
Proof.
  intros ->. destruct current as [[old [high|]]|];
    cbn [mirror_open_with_preflight mirror_open_checked];
    repeat rewrite Nat.eqb_refl; reflexivity.
Qed.

Theorem mirror_open_split_requires_inventory_deletions_and_verified_copy old high
    inventory_valid deletions_valid verified_low_copy n :
  mirror_open_checked (Some (old, Some high)) inventory_valid deletions_valid verified_low_copy
    = Some (Ready n) ->
  inventory_valid = true /\ deletions_valid = true /\ verified_low_copy = HighCeiling /\ n = high.
Proof.
  destruct inventory_valid, deletions_valid, verified_low_copy; simpl; try discriminate.
  intros E. inversion E. auto.
Qed.

Print Assumptions one_held_mirror_observation_matches_repeated_preflight.
Print Assumptions mirror_open_split_requires_inventory_deletions_and_verified_copy.
(* The cold shortcut buys no new authority: before it writes either marker,
   both final bounds must fit, including the marker and protected Data credit.
   After the barrier, the shared publisher still needs the ordinary fresh
   plan and the settled ceiling. Protected bytes are not spendable by refill. *)
Definition funded_refill free marker checkpoint protected :=
  marker + checkpoint + protected <=? free.

Lemma funded_refill_leaves_checkpoint_and_protected free marker checkpoint protected spent :
  funded_refill free marker checkpoint protected = true -> spent <= marker ->
  checkpoint + protected <= free - spent.
Proof. unfold funded_refill. intros H S. apply Nat.leb_le in H. lia. Qed.

Definition may_stage_after_mirror_refill old proposed synced left right
    fresh_plan first inputs :=
  fresh_plan && may_stage (reservation_result old proposed synced (cons left (cons right nil)))
    first (S inputs).

Theorem mirror_refill_requires_both_exact_copies old proposed synced left right plan first inputs :
  may_stage_after_mirror_refill old proposed synced left right plan first inputs = true ->
  plan = true /\ synced = true /\ left = Some proposed /\ right = Some proposed /\
  first + inputs <= proposed.
Proof.
  unfold may_stage_after_mirror_refill. intro Stage.
  apply andb_true_iff in Stage as [Plan Stage].
  destruct (reservation_result old proposed synced (cons left (cons right nil))) eqn:R;
    [|discriminate].
  assert (ceiling = proposed) as ->.
  { unfold reservation_result in R. destruct (_ && _); congruence. }
  apply complete_reservation_verifies_every_copy in R as [Sync [_ Copies]].
  rewrite Forall_forall in Copies.
  pose proof (Copies left (or_introl eq_refl)) as L.
  pose proof (Copies right (or_intror (or_introl eq_refl))) as Rt.
  pose proof (allocated_batch_fits proposed first (S inputs) inputs Stage (Nat.lt_succ_diag_r inputs)).
  destruct H as [_ Bound]. repeat split; try assumption; now symmetry.
Qed.

Print Assumptions funded_refill_leaves_checkpoint_and_protected.
Print Assumptions mirror_refill_requires_both_exact_copies.

(* The ready pair prices one checkpoint for both sides. A clean quote
   refusal leaves both requests eligible for serial admission. Once the
   marker attempt is uncertain there is no serial retry on that owner. *)
Inductive ready_pair_after_refill := PairDeclines | PairReprice | PairFences.

Definition pair_refill_outcome (funded : bool) old proposed synced copies :=
  if funded then
    match reservation_result old proposed synced copies with
    | Ready _ => PairReprice
    | Pending _ _ => PairFences
    end
  else PairDeclines.

Theorem pair_failed_marker_fences_both old proposed copies :
  pair_refill_outcome true old proposed false copies = PairFences.
Proof. reflexivity. Qed.

Theorem pair_refill_reprices_only_a_funded_verified_marker funded old proposed synced copies :
  pair_refill_outcome funded old proposed synced copies = PairReprice ->
  funded = true /\ synced = true /\ uniform copies proposed.
Proof.
  unfold pair_refill_outcome. destruct funded; [|discriminate].
  destruct (reservation_result old proposed synced copies) eqn:R; [|discriminate].
  intros _. split; [reflexivity|].
  assert (ceiling = proposed) as ->.
  { unfold reservation_result in R. destruct (_ && _); congruence. }
  now apply complete_reservation_verifies_every_copy in R.
Qed.

(* The standalone singleton can reuse the same decision. Its sole copy
   must be verified, and the fresh quote must still cover both requests. *)
Theorem singleton_pair_refill_reprices funded old proposed synced copy :
  pair_refill_outcome funded old proposed synced (copy :: nil)%list = PairReprice ->
  funded = true /\ synced = true /\ copy = Some proposed.
Proof.
  intro R. apply pair_refill_reprices_only_a_funded_verified_marker in R
    as [F [S [_ Copies]]]. inversion Copies. auto.
Qed.

(* The admitted nonwriting views share the same old receipt limit. An exact
   selected root is evidence for reads, not permission to repair or allocate. *)
Definition readonly_split_root split exact_selected_root old generation :=
  split && exact_selected_root && (generation <=? old).

Theorem readonly_split_root_stays_within_old_authority
    old high reserve batch parent tail highest root first count :
  readonly_split_root
    (recoverable_ceiling_split old high reserve batch parent tail highest)
    true old root = true ->
  root <= old /\ highest <= old /\ may_stage (Pending old high) first count = false.
Proof.
  unfold readonly_split_root. intro Accepted.
  apply andb_true_iff in Accepted as [Split Root].
  rewrite andb_true_r in Split.
  apply ceiling_split_never_licenses_receipts_above_old in Split as [_ [_ [_ Highest]]].
  split; [now apply Nat.leb_le|now split].
Qed.

Print Assumptions readonly_split_root_stays_within_old_authority.

(* A selected root may still name older file, directory and volume records.
   Assume all reachable receipts are in the verified inventory. The mounted
   probe and read-only service use that same inventory under one held claim. *)
Theorem mounted_split_covers_every_reachable_receipt
    old high reserve batch parent tail highest root first count receipts :
  readonly_split_root
    (recoverable_ceiling_split old high reserve batch parent tail highest)
    true old root = true ->
  inventory_within highest receipts ->
  root <= old /\ inventory_within old receipts /\
  may_stage (Pending old high) first count = false.
Proof.
  intros View Inventory.
  pose proof (readonly_split_root_stays_within_old_authority
    old high reserve batch parent tail highest root first count View)
    as [Selected [Limit PendingOnly]].
  split; [exact Selected|]. split; [|exact PendingOnly].
  unfold inventory_within in Inventory |- *.
  rewrite Forall_forall in Inventory |- *.
  intros g Member. specialize (Inventory g Member). lia.
Qed.

Print Assumptions mounted_split_covers_every_reachable_receipt.
