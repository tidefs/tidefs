(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith Bool Lia.
Import ListNotations.

(* One live owner. A row is the retained payload's dataset and byte charge;
   each cache releases only the rows it removes, including on teardown. *)
Definition row := (nat * nat)%type.
Definition used (rows : list row) := fold_right (fun x n => snd x + n) 0 rows.
Definition owned d := filter (fun x : row => fst x =? d).
Definition admit pool_limit dataset_limit d bytes rows :=
  if (used rows + bytes <=? pool_limit) &&
     (used (owned d rows) + bytes <=? dataset_limit)
  then (d, bytes) :: rows else rows.

Theorem admit_respects_both_limits p q d n rows :
  used rows <= p -> (forall ds, used (owned ds rows) <= q) ->
  used (admit p q d n rows) <= p /\
    forall ds, used (owned ds (admit p q d n rows)) <= q.
Proof.
  intros P Q. unfold admit.
  destruct ((used rows + n <=? p) && (used (owned d rows) + n <=? q)) eqn:H;
    [|auto]. apply andb_true_iff in H as [A B].
  apply Nat.leb_le in A, B. split; [simpl; lia|]. intro ds.
  change (used (if d =? ds then (d,n)::owned ds rows else owned ds rows) <= q).
  destruct (d =? ds) eqn:E; [|apply Q].
  apply Nat.eqb_eq in E. subst ds. simpl. lia.
Qed.

Theorem evict_releases_only_removed_row before after d n other :
  used (before ++ (d,n)::after) = used (before ++ after) + n /\
  (other <> d -> owned other (before ++ (d,n)::after) = owned other (before ++ after)).
Proof.
  induction before as [|[a b] rest IH]; simpl.
  - split; [lia|]. intro N. unfold owned. simpl.
    assert ((d =? other) = false) by (apply Nat.eqb_neq; congruence).
    now rewrite H.
  - destruct IH as [U O]. split; [lia|]. intro N. specialize (O N).
    unfold owned in *. simpl. now rewrite O.
Qed.

(* Fixed class reservations share one owner envelope without the payload
   class spending the inode class's protected budget, or vice versa. *)
Theorem separate_reservations_bound_owner payload inodes p i ram :
  used payload <= p -> used inodes <= i -> p + i <= ram ->
  used payload + used inodes <= ram.
Proof. lia. Qed.

(* Invoke the namespace consumer on the decoded row before deciding whether
   to keep it. A denied fill cannot turn an existing name into ENOTDIR. *)
Definition serve_directory {Dir Answer} (consume : Dir -> Answer) dir (retain : bool) :=
  (consume dir, if retain then Some dir else None).

Theorem denied_directory_fill_preserves_reply {Dir Answer}
    (consume : Dir -> Answer) dir :
  fst (serve_directory consume dir false) = fst (serve_directory consume dir true).
Proof. reflexivity. Qed.

(* The adapter installs a fixed budget before serving. With zero capacity
   there can be no resident hit or admitted fill. Skipping those steps
   preserves the authoritative reply, including failures. *)
Definition serve_payload_miss {A E} limit (answer : A + E) :=
  (answer, match limit, answer with S _, inl bytes => Some bytes | _, _ => None end).

Theorem zero_payload_limit_keeps_reply_without_fill {A E} (answer : A + E) :
  serve_payload_miss 0 answer = (answer, None).
Proof. destruct answer; reflexivity. Qed.

Print Assumptions zero_payload_limit_keeps_reply_without_fill.

(* The remembered weight of an evicted inode guides ARC, but does not
   charge the governor. Cache its sum without changing the order or the
   heuristic's inputs. Rust keeps exact totals for these bounded lanes. *)
Section GhostWeight.
  Definition ghost_sum (weights : list nat) := fold_right Nat.add 0 weights.

  Theorem ghost_push_exact xs total w :
    total = ghost_sum xs -> w + total = ghost_sum (w :: xs).
  Proof. now intros ->. Qed.

  Theorem ghost_remove_exact before w after total :
    total = ghost_sum (before ++ w :: after) ->
    total - w = ghost_sum (before ++ after).
  Proof.
    intros ->. assert (Sum : ghost_sum (before ++ w :: after) = w + ghost_sum (before ++ after)).
    { induction before as [|n rest IH]; simpl in *; lia. }
    lia.
  Qed.

  Theorem ghost_filter_exact (keep : nat -> bool) xs total :
    total = ghost_sum xs ->
    total - ghost_sum (filter (fun w => negb (keep w)) xs) =
      ghost_sum (filter keep xs).
  Proof.
    intros ->. assert (Split : ghost_sum xs = ghost_sum (filter keep xs) +
      ghost_sum (filter (fun w => negb (keep w)) xs)).
    { induction xs as [|w rest IH]; simpl; [reflexivity|].
      destruct (keep w); simpl; lia. }
    lia.
  Qed.
End GhostWeight.

Print Assumptions ghost_push_exact.
Print Assumptions ghost_remove_exact.
Print Assumptions ghost_filter_exact.

(* Charge the retained payload and allocated tables together. A private
   candidate table does not enter residency until its net growth is funded. *)
Definition funded_refill free payload tables next_payload next_tables :=
  if next_payload + next_tables <=? payload + tables + free
  then (next_payload, next_tables) else (payload, tables).

Theorem funded_refill_bounds_combined_weight free payload tables next_payload next_tables :
  let '(p, t) := funded_refill free payload tables next_payload next_tables in
  p + t <= payload + tables + free.
Proof.
  unfold funded_refill. destruct (_ <=? _) eqn:H; [now apply Nat.leb_le in H | lia].
Qed.

Theorem unfunded_refill_preserves_residency free payload tables next_payload next_tables :
  payload + tables + free < next_payload + next_tables ->
  funded_refill free payload tables next_payload next_tables = (payload, tables).
Proof. intros H. unfold funded_refill. apply Nat.leb_gt in H. now rewrite H. Qed.

Print Assumptions funded_refill_bounds_combined_weight.
Print Assumptions unfunded_refill_preserves_residency.

(* The donor cannot acquire a request until the recipient has backing
   storage. Failed preparation leaves both caches and their credit alone. *)
Definition funded_payload_exchange {State} (prepare : bool)
    (exchange : State -> State) (before : State) : State :=
  if prepare then exchange before else before.

Theorem unprepared_payload_cannot_spend_credit
    {State} (exchange : State -> State) before :
  funded_payload_exchange false exchange before = before.
Proof. reflexivity. Qed.

Print Assumptions unprepared_payload_cannot_spend_credit.

(* The provisional forward charge includes table growth and all selected
   pages. If preparation fails, demand starts from the original charge. *)
Definition finish_forward_charge (prepared : bool) (held tables pages : nat) :=
  let ticket := tables + pages in
  let charged := held + ticket in
  if prepared then charged else charged - ticket.

Theorem failed_forward_prepare_releases_full_ticket held tables pages :
  finish_forward_charge false held tables pages = held.
Proof. unfold finish_forward_charge. lia. Qed.

Theorem prepared_forward_copy_carries_full_charge held tables pages :
  finish_forward_charge true held tables pages = held + (tables + pages).
Proof. reflexivity. Qed.

Print Assumptions failed_forward_prepare_releases_full_ticket.
Print Assumptions prepared_forward_copy_carries_full_charge.

(* The one manifest reservation is part of the same ledger as payload.
   There is no independently sampled copy of its charge. *)
Definition manifest_charge (slot : option row) (dataset : nat) :=
  match slot with
  | Some (owner, bytes) => if owner =? dataset then bytes else 0
  | None => 0
  end.

Definition manifest_view rows slot dataset :=
  let bytes := manifest_charge slot dataset in
  (used (owned dataset rows) + bytes, bytes).

Theorem manifest_is_part_of_each_dataset_total rows slot dataset :
  snd (manifest_view rows slot dataset) <= fst (manifest_view rows slot dataset).
Proof. unfold manifest_view; simpl; lia. Qed.

Theorem release_manifest_keeps_payload_charge rows dataset :
  manifest_view rows None dataset = (used (owned dataset rows), 0).
Proof. unfold manifest_view; simpl; now rewrite Nat.add_0_r. Qed.

Theorem manifest_charge_belongs_to_one_dataset owner other bytes :
  owner <> other -> manifest_charge (Some (owner, bytes)) other = 0.
Proof. intro different; unfold manifest_charge; apply Nat.eqb_neq in different; now rewrite different. Qed.

Print Assumptions manifest_is_part_of_each_dataset_total.
Print Assumptions release_manifest_keeps_payload_charge.
Print Assumptions manifest_charge_belongs_to_one_dataset.

(* A detached path is not a joined carrier. Release only the reservation
   belonging to the joined dataset, from the same ledger as its total. *)
Definition retire_manifest (joined : bool) (dataset : nat) (slot : option row) :=
  match joined, slot with
  | true, Some (owner, _) => if owner =? dataset then None else slot
  | _, _ => slot
  end.

Theorem unjoined_manifest_stays_charged dataset slot :
  retire_manifest false dataset slot = slot.
Proof. reflexivity. Qed.

Theorem joined_manifest_releases_its_charge rows dataset bytes :
  manifest_view rows (retire_manifest true dataset (Some (dataset, bytes))) dataset =
  (used (owned dataset rows), 0).
Proof. unfold retire_manifest. rewrite Nat.eqb_refl. apply release_manifest_keeps_payload_charge. Qed.

Theorem joining_sibling_preserves_manifest dataset owner bytes :
  owner <> dataset -> retire_manifest true dataset (Some (owner, bytes)) = Some (owner, bytes).
Proof. intro different; unfold retire_manifest; apply Nat.eqb_neq in different; now rewrite different. Qed.

(* Replacing a carrier is not a new import. Reuse fixed authority only
   when the original managed root was admitted, and the new one is RO. *)
Definition managed_remount_fixed (root import_fixed carrier_read_only : bool) :=
  andb root (andb import_fixed carrier_read_only).

Theorem remounted_fixed_root_preserves_policy :
  managed_remount_fixed true true true = true.
Proof. reflexivity. Qed.

Theorem remount_cannot_promote_a_mutable_import root read_only :
  managed_remount_fixed root false read_only = false.
Proof. destruct root; reflexivity. Qed.

Theorem fixed_remount_requires_root_and_read_only root fixed read_only :
  managed_remount_fixed root fixed read_only = true -> root = true /\ read_only = true.
Proof. destruct root, fixed, read_only; simpl; intuition discriminate. Qed.

(* Retirement folds only activity. None records a missed final sample. *)
Definition fold_retired (prior final : option nat) : option nat :=
  match prior, final with
  | Some total, Some activity => Some (total + activity)
  | _, _ => None
  end.

Theorem retired_activity_ignores_residency prior (final : option (nat * nat)) :
  (match prior, final with
   | Some total, Some (activity, _) => Some (total + activity)
   | _, _ => None
   end) = fold_retired prior (option_map fst final).
Proof. destruct prior, final as [[activity residency]|]; reflexivity. Qed.

(* The detailed status classifies the live sample against the separate
   charge snapshot. Retired activity, catalog rows, and unsampled mounts
   cannot contribute an idle dataset. *)
Definition idle_read_datasets (live : option (list (nat * (bool * bool))))
    (charged : list nat) :=
  option_map (fun rows => map fst (filter (fun x =>
    negb (existsb (Nat.eqb (fst x)) charged || fst (snd x) || snd (snd x))) rows)) live.

Theorem idle_dataset_has_a_live_sample datasets charged d :
  In d datasets -> forall live, idle_read_datasets live charged = Some datasets ->
    exists samples, live = Some samples /\ In (d, (false, false)) samples
      /\ ~ In d charged.
Proof.
  intros InResult [samples|] Report; [|discriminate].
  inversion Report; subst datasets. apply in_map_iff in InResult.
  destruct InResult as [[id [activity history]] [Id Included]].
  simpl in Id; subst id. apply filter_In in Included as [InLive Idle].
  simpl in Idle. apply negb_true_iff in Idle.
  repeat rewrite orb_false_iff in Idle.
  destruct Idle as [[NoCharge ->] ->].
  exists samples. repeat split; auto.
  intro InCharged. assert (existsb (Nat.eqb d) charged = true).
  { apply existsb_exists. exists d; split; [exact InCharged|apply Nat.eqb_refl]. }
  congruence.
Qed.

Theorem idle_dataset_list_requires_complete_live_sampling charged :
  idle_read_datasets None charged = None.
Proof. reflexivity. Qed.

Theorem idle_dataset_visible_without_charge d :
  idle_read_datasets (Some [(d, (false, false))]) [] = Some [d].
Proof. reflexivity. Qed.

Print Assumptions idle_dataset_has_a_live_sample.
Print Assumptions idle_dataset_list_requires_complete_live_sampling.
Print Assumptions idle_dataset_visible_without_charge.
