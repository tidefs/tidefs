(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Require Import NodeWorkerSlots.
Import ListNotations.

(* Reporting explains the observed decision at import. It does not
   reopen policy or attach a slot to an owner that bypassed admission. *)
Inductive whole_pool_admission :=
| PolicyAbsent | SlotReserved | PolicyDisabled | SlotsBusy | PolicyError.

Definition bypass_reason decision :=
  match decision with
  | PolicyAbsent | SlotReserved => None
  | PolicyDisabled | SlotsBusy | PolicyError => Some decision
  end.

Definition admitted_budget configured decision :=
  match decision with PolicyAbsent | SlotReserved => configured | _ => 0 end.

Theorem reported_bypass_has_zero_budget configured decision reason :
  bypass_reason decision = Some reason ->
  reason = decision /\ admitted_budget configured decision = 0.
Proof. destruct decision; simpl; intros E; try discriminate; now inversion E. Qed.

Theorem bypass_reasons_distinguish_import_decisions left right reason :
  bypass_reason left = Some reason -> bypass_reason right = Some reason -> left = right.
Proof. destruct left, right; simpl; congruence. Qed.

Print Assumptions reported_bypass_has_zero_budget.
Print Assumptions bypass_reasons_distinguish_import_decisions.

(* One governor keeps its kernel slot until its last cache reference dies.
   A denied governor has a zero envelope. Pool and dataset admission are
   independent: their retained weights fit entirely within this envelope. *)
Definition resident := (nat * nat)%type.
Definition total (owners : list resident) :=
  fold_right (fun row n => snd row + n) 0 owners.

Theorem owners_cannot_exceed_reservation cap unit owners :
  bounded cap (map fst owners) ->
  Forall (fun row => snd row <= unit) owners ->
  total owners <= cap * unit.
Proof.
  intros Slots Each.
  pose proof (locks_bound_admission cap (map fst owners) Slots) as Count.
  rewrite length_map in Count.
  assert (Weight : total owners <= length owners * unit).
  { clear Slots Count. induction Each; simpl in *; lia. }
  eapply Nat.le_trans; [exact Weight|]. apply Nat.mul_le_mono_r. exact Count.
Qed.

Theorem owner_exit_releases_exact_slot cap unit before after id weight :
  bounded cap (map fst (before ++ (id, weight) :: after)) ->
  Forall (fun row => snd row <= unit) (before ++ (id, weight) :: after) ->
  ~ In id (map fst (before ++ after)) /\
  total (before ++ (id, weight) :: after) = total (before ++ after) + weight.
Proof.
  intros [Unique _] Each. clear Each.
  split.
  - rewrite map_app in *. simpl in Unique.
    induction before as [|[slot n] rest IH]; simpl in *.
    + inversion Unique; assumption.
    + inversion Unique as [| a rest' Fresh Tail]; subst.
      intros [Same | Inside].
      * apply Fresh. apply in_or_app. right. now left.
      * now apply (IH Tail).
  - clear Unique. induction before as [|[slot n] rest IH]; simpl; [lia|].
    rewrite IH. lia.
Qed.

(* The outer kernel lock picks one interpretation of a slot. Shared
   readers additionally lock one distinct cell within its finite range. *)
Inductive slot : Type :=
| WholePool (used : nat)
| PeerReaders (readers : list resident).

Definition slot_weight entry :=
  match entry with WholePool n => n | PeerReaders readers => total readers end.

Definition slot_bounded cells unit entry :=
  match entry with
  | WholePool n => n <= cells * unit
  | PeerReaders readers =>
      bounded cells (map fst readers) /\ Forall (fun row => snd row <= unit) readers
  end.

Theorem mixed_roster_bound entries cells unit :
  Forall (slot_bounded cells unit) entries ->
  fold_right (fun entry n => slot_weight entry + n) 0 entries <=
    length entries * (cells * unit).
Proof.
  induction 1 as [|entry rest Head Tail IH]; [simpl; lia|].
  destruct entry; simpl in Head |- *; [lia|].
  destruct Head as [Unique Charge].
  pose proof (owners_cannot_exceed_reservation cells unit readers Unique Charge).
  lia.
Qed.

(* The probe splits the original cell list at its dataset-derived offset,
   then scans its suffix and prefix. The kernel lock remains the authority. *)
Definition rotated_cells (cells : list nat) first := skipn first cells ++ firstn first cells.

Theorem rotated_cells_cover_roster cells first cell :
  In cell (rotated_cells cells first) <-> In cell cells.
Proof.
  unfold rotated_cells. rewrite in_app_iff, or_comm.
  rewrite <- in_app_iff. now rewrite firstn_skipn.
Qed.

Theorem rotated_cells_preserve_attempt_bound cells first :
  length (rotated_cells cells first) = length cells.
Proof.
  unfold rotated_cells. rewrite length_app, Nat.add_comm, <- length_app.
  now rewrite firstn_skipn.
Qed.

Print Assumptions rotated_cells_cover_roster.
Print Assumptions rotated_cells_preserve_attempt_bound.

(* Equal dataset identities always select the same lock cell. Collisions
   can deny another dataset, but cannot permit a duplicate admission. *)
Theorem equal_dataset_not_admitted_twice {Dataset} (cell : Dataset -> nat) left right rest :
  NoDup (map cell (left :: right :: rest)) -> left <> right.
Proof. simpl; intros Unique Same; subst; inversion Unique; auto with datatypes. Qed.

(* The directory descriptor defines the mount for the policy file and
   every slot. Crossing a mount cannot establish shared lock custody.
   This models the kernel's fd-relative open result, not inode equality. *)
Definition usable_roster policy entries :=
  forallb (Nat.eqb policy) entries.

Theorem accepted_roster_stays_on_policy_mount policy limit slots :
  usable_roster policy (limit :: slots) = true ->
  limit = policy /\ Forall (eq policy) slots.
Proof.
  unfold usable_roster. simpl. rewrite Bool.andb_true_iff, Nat.eqb_eq.
  intros [L S]; split; [symmetry; exact L|].
  apply Forall_forall. intros id InSlot.
  apply forallb_forall with (x := id) in S; [now apply Nat.eqb_eq in S | exact InSlot].
Qed.

(* The parent descriptor also fixes the mount of the policy directory.
   A complete alternate policy mounted at the same name must not create
   a second interpretation of the host's slot roster. *)
Definition usable_policy parent policy limit slots :=
  andb (parent =? policy) (usable_roster policy (limit :: slots)).

Theorem accepted_policy_stays_on_parent_mount parent policy limit slots :
  usable_policy parent policy limit slots = true ->
  policy = parent /\ limit = policy /\ Forall (eq policy) slots.
Proof.
  unfold usable_policy. rewrite Bool.andb_true_iff, Nat.eqb_eq.
  intros [Parent Roster].
  destruct (accepted_roster_stays_on_policy_mount _ _ _ Roster) as [Limit Slots].
  split.
  - symmetry; exact Parent.
  - split; assumption.
Qed.

(* Start at the host runtime mount. Failure to resolve the TideFS
   directory on that mount is not evidence that the policy is absent. *)
Definition usable_host_policy anchor runtime policy limit slots :=
  andb (anchor =? runtime) (usable_policy runtime policy limit slots).

Theorem accepted_host_policy_uses_anchor anchor runtime policy limit slots :
  usable_host_policy anchor runtime policy limit slots = true ->
  runtime = anchor /\ policy = anchor /\ limit = anchor /\ Forall (eq anchor) slots.
Proof.
  unfold usable_host_policy. rewrite Bool.andb_true_iff, Nat.eqb_eq.
  intros [Runtime Policy]. subst runtime.
  destruct (accepted_policy_stays_on_parent_mount _ _ _ _ Policy) as [P [L S]].
  subst policy. auto.
Qed.
Print Assumptions accepted_host_policy_uses_anchor.

(* Frequency records serve optional prune notifications, not the kernel's
   lookup references. An unavailable boundary neither records nor scans. *)
Definition prune_observe (available : bool) (history : list nat) ino :=
  if available then ino :: history else history.

Definition prune_scan (available pressure : bool) :=
  andb available pressure.

Theorem unavailable_prune_leaves_history_and_skips_scan history ino pressure :
  prune_observe false history ino = history /\ prune_scan false pressure = false.
Proof. split; reflexivity. Qed.

Print Assumptions unavailable_prune_leaves_history_and_skips_scan.

(* Attribute replies and inode ARC entries share the same dataset quota.
   A live hit or refresh replaces no charge. Removing entries returns only
   their own weight, after they have left the cache. *)
Definition admit_attribute cap inode attr weight :=
  if inode + attr + weight <=? cap then attr + weight else attr.

Theorem attribute_admission_preserves_dataset_cap cap inode attr weight :
  inode + attr <= cap -> inode + admit_attribute cap inode attr weight <= cap.
Proof.
  intros Bound. unfold admit_attribute.
  destruct (inode + attr + weight <=? cap) eqn:E; [apply Nat.leb_le in E; lia|exact Bound].
Qed.

Theorem attribute_expiry_keeps_inode_charge inode kept expired :
  inode + (kept + expired) - expired = inode + kept.
Proof. lia. Qed.
Print Assumptions attribute_admission_preserves_dataset_cap.
Print Assumptions attribute_expiry_keeps_inode_charge.

(* Name replies spend the same dataset credit as inode and attribute
   records. An invalidation returns only the removed name's weight. *)
Theorem name_invalidation_preserves_other_charges inode attr names weight :
  inode + attr + (names + weight) - weight = inode + attr + names.
Proof. lia. Qed.

Theorem name_admission_preserves_dataset_cap cap inode attr names weight :
  inode + attr + names <= cap ->
  inode + attr + admit_attribute cap (inode + attr) names weight <= cap.
Proof. apply attribute_admission_preserves_dataset_cap. Qed.
Print Assumptions name_invalidation_preserves_other_charges.
Print Assumptions name_admission_preserves_dataset_cap.

(* Sweep the cache's own expired names before requesting a fresh charge.
   This model assumes one captured clock value, also used to set expiry. *)
Definition live_names now (rows : list (nat * nat)) :=
  filter (fun row => now <? fst row) rows.

Theorem name_sweep_keeps_exact_live_entries now rows row :
  In row (live_names now rows) <-> In row rows /\ now < fst row.
Proof. unfold live_names. rewrite filter_In, Nat.ltb_lt. reflexivity. Qed.

Theorem name_sweep_releases_only_expired_weight now rows other :
  other + total rows = other + total (live_names now rows) +
    total (filter (fun row => fst row <=? now) rows).
Proof.
  induction rows as [|[expiry weight] rows IH]; simpl; [lia|].
  unfold live_names in *; simpl in *. destruct (now <? expiry) eqn:E.
  - apply Nat.ltb_lt in E. rewrite (proj2 (Nat.leb_gt _ _) E). simpl. lia.
  - apply Nat.ltb_ge in E. rewrite (proj2 (Nat.leb_le _ _) E). simpl. lia.
Qed.
Print Assumptions name_sweep_keeps_exact_live_entries.
Print Assumptions name_sweep_releases_only_expired_weight.

(* Replacement spends only space guaranteed by the exact resident victims
   of this cache. Shared credit must be acquired before changing the set. *)
Definition refill_weight room before victims incoming :=
  if incoming - victims <=? room then before - victims + incoming else before.

Theorem refused_refill_keeps_weight room before victims incoming :
  room < incoming - victims -> refill_weight room before victims incoming = before.
Proof. intro H. unfold refill_weight. now rewrite (proj2 (Nat.leb_gt _ _) H). Qed.

Theorem refill_reservation_bounds_residency room before victims incoming :
  victims <= before -> refill_weight room before victims incoming <= before + room.
Proof.
  intro V. unfold refill_weight. destruct (incoming - victims <=? room) eqn:E;
    [apply Nat.leb_le in E |]; lia.
Qed.
Print Assumptions refused_refill_keeps_weight.
Print Assumptions refill_reservation_bounds_residency.

(* The inode ARC and derived replies spend the same dataset allowance.
   A planned victim stays charged while the vacancy is offered to neither
   another cache nor an unfunded replacement. *)
Theorem inode_refill_refusal_preserves_charge cap other before victims incoming :
  cap - (other + before) < incoming - victims ->
  other + refill_weight (cap - (other + before)) before victims incoming = other + before.
Proof. intro H. now rewrite refused_refill_keeps_weight. Qed.

Theorem inode_refill_cannot_spend_another_caches_charge cap other before victims incoming :
  other + before <= cap -> victims <= before ->
  other + refill_weight (cap - (other + before)) before victims incoming <= cap.
Proof.
  intros C V.
  pose proof (refill_reservation_bounds_residency (cap - (other + before)) before victims incoming V).
  lia.
Qed.

Print Assumptions inode_refill_refusal_preserves_charge.
Print Assumptions inode_refill_cannot_spend_another_caches_charge.

(* A disabled negative reply cache supplies no hit and may not acquire
   inode credit. The backing lookup still supplies the result. *)
Definition negative_lookup_cache ttl hit missing :=
  if ttl =? 0 then (false, false) else (hit, andb (negb hit) missing).

Theorem zero_negative_ttl_neither_hits_nor_charges hit missing :
  negative_lookup_cache 0 hit missing = (false, false).
Proof. reflexivity. Qed.
Print Assumptions zero_negative_ttl_neither_hits_nor_charges.

(* Backing capacity can be reduced after removing replies. Neither the
   live set nor its charge depends on the capacity decision. *)
Definition attr_table_shrink live peak := orb (live =? 0) (4 * live <=? peak).
Definition attr_table_remove live peak removed :=
  let retained := live - removed in
  (retained, if attr_table_shrink retained peak then retained else peak).

Theorem attr_table_removal_releases_exact_weight live peak removed weight :
  removed <= live ->
  fst (attr_table_remove live peak removed) * weight + removed * weight = live * weight.
Proof. intro H. simpl. rewrite <- Nat.mul_add_distr_r. f_equal. lia. Qed.

Theorem empty_attr_table_drops_high_water peak live :
  attr_table_remove live peak live = (0, 0).
Proof. unfold attr_table_remove. now rewrite Nat.sub_diag. Qed.

Print Assumptions attr_table_removal_releases_exact_weight.
Print Assumptions empty_attr_table_drops_high_water.

(* Linux arbitrates exact inode and byte pairs. Claim bytes for dataset
   identities must be disjoint from the payload cell range on slot zero. *)
Definition dataset_byte cells hash := cells + hash.
Definition dataset_lock (slot_zero limit_inode cells hash : nat) :=
  (slot_zero, dataset_byte cells hash).

Theorem dataset_byte_is_not_a_payload_cell cells hash cell :
  cell < cells -> dataset_byte cells hash <> cell.
Proof. unfold dataset_byte. lia. Qed.

Theorem same_dataset_lock_survives_count_file_replacement slot_zero before after cells hash :
  dataset_lock slot_zero before cells hash = dataset_lock slot_zero after cells hash.
Proof. reflexivity. Qed.

Print Assumptions dataset_byte_is_not_a_payload_cell.
Print Assumptions same_dataset_lock_survives_count_file_replacement.

(* History can use only headroom after the incoming resident is funded.
   Refusal preserves the history already charged and the resident result. *)
Definition history_growth room current requested :=
  if requested <=? room then current + requested else current.

Theorem history_growth_fits_room room current requested :
  history_growth room current requested <= current + room.
Proof.
  unfold history_growth. destruct (requested <=? room) eqn:E;
    [apply Nat.leb_le in E |]; lia.
Qed.

Theorem history_refusal_keeps_funded_resident room current requested resident :
  room < requested ->
  resident + history_growth room current requested = resident + current.
Proof. intro H. unfold history_growth. now rewrite (proj2 (Nat.leb_gt _ _) H). Qed.

Print Assumptions history_growth_fits_room.
Print Assumptions history_refusal_keeps_funded_resident.

(* On one trusted roster inode, flock gives an exclusive policy update
   only when no shared reservation is live. Readers see old or new count,
   with exactly the same slot identities in either committed policy. *)
Definition update_count (busy ready : bool) (old next : nat) (slots : list nat) :=
  ((if busy || negb ready then old else next), slots).

Theorem count_update_refuses_live_carrier ready old next slots :
  update_count true ready old next slots = (old, slots).
Proof. reflexivity. Qed.

Theorem count_update_keeps_slot_identities busy ready old next slots :
  snd (update_count busy ready old next slots) = slots.
Proof. reflexivity. Qed.

Theorem count_update_needs_exclusion_and_prevalidated_roster busy ready old next slots :
  fst (update_count busy ready old next slots) <> old -> busy = false /\ ready = true.
Proof. destruct busy, ready; simpl; intuition. Qed.

Print Assumptions count_update_refuses_live_carrier.
Print Assumptions count_update_keeps_slot_identities.
Print Assumptions count_update_needs_exclusion_and_prevalidated_roster.

(* Staging contents are private until the complete roster's no-replace
   rename. The old visible policy (if any) wins even with a ready stage. *)
Definition initialize_policy (ready : bool) (visible : option (nat * list nat)) count roster :=
  match visible with
  | Some _ => visible
  | None => if ready then Some (count, roster) else None
  end.

Theorem unready_stage_does_not_publish visible count roster :
  initialize_policy false visible count roster = visible.
Proof. now destruct visible. Qed.

Theorem initial_publication_never_replaces current ready count roster :
  initialize_policy ready (Some current) count roster = Some current.
Proof. reflexivity. Qed.

Theorem first_complete_publication_keeps_lock_roster count roster later other ready :
  initialize_policy ready (initialize_policy true None count roster) later other =
  Some (count, roster).
Proof. reflexivity. Qed.

Print Assumptions unready_stage_does_not_publish.
Print Assumptions initial_publication_never_replaces.
Print Assumptions first_complete_publication_keeps_lock_roster.

(* Both cache roles hold shared guards before testing absence. The kernel
   excludes the initial publisher until every such guard is released. *)
Definition guarded_initialize mounted peer ready visible count roster :=
  if mounted || peer then visible else initialize_policy ready visible count roster.

Theorem unconfigured_cache_refuses_initialization mounted peer ready count roster :
  mounted = true \/ peer = true ->
  guarded_initialize mounted peer ready None count roster = None.
Proof. intros [-> | ->]; [reflexivity | now destruct mounted]. Qed.

Theorem final_guard_drain_allows_complete_initialization count roster :
  guarded_initialize false false true None count roster = Some (count, roster).
Proof. reflexivity. Qed.

Print Assumptions unconfigured_cache_refuses_initialization.
Print Assumptions final_guard_drain_allows_complete_initialization.

(* Snapshot governors enter the same cell roster as the peer read role;
   a refusal exposes no clean-cache budget to that governor. *)
Definition snapshot_budget configured admitted cell legacy :=
  if configured : bool then if admitted : bool then cell else 0 else legacy.
Theorem snapshot_bound configured_credit cell legacy :
  snapshot_budget true configured_credit cell legacy <= cell.
Proof. unfold snapshot_budget. destruct configured_credit; lia. Qed.
Theorem denied_snapshot_has_no_budget cell legacy : snapshot_budget true false cell legacy = 0.
Proof. reflexivity. Qed.
Print Assumptions snapshot_bound.
Print Assumptions denied_snapshot_has_no_budget.

(* Delivery happens after the policy operation. A failed sink leaves the
   admitted count and roster in place and retains the successful receipt. *)
Definition deliver_policy_receipt (policy : nat * list nat)
    (receipt : option (option nat * nat)) (written flushed : bool) :=
  (policy, match receipt with
  | None => (1, None)
  | Some counts => if written && flushed then (0, None) else (1, Some counts)
  end).

Theorem failed_initialize_policy_receipt_keeps_count count slots written flushed :
  written = false \/ flushed = false ->
  deliver_policy_receipt (count, slots) (Some (None, count)) written flushed =
  ((count, slots), (1, Some (None, count))).
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Theorem failed_update_count_receipt_keeps_roster old next slots written flushed :
  written = false \/ flushed = false ->
  deliver_policy_receipt (update_count false true old next slots)
    (Some (Some old, next)) written flushed = ((next, slots), (1, Some (Some old, next))).
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Print Assumptions failed_initialize_policy_receipt_keeps_count.
Print Assumptions failed_update_count_receipt_keeps_roster.
