(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.
From Stdlib Require Import List PeanoNat.

(* Rows are collected only while the matching exported roster is retained
   under the import claim. The callback has read authority, not activation. *)
Definition inspect {Media Rows : Type} (claimed exported roster : bool)
    (read : Media -> option Rows) (media : Media) : option Rows * Media :=
  if claimed && exported && roster then (read media, media) else (None, media).

Theorem listing_leaves_media_unchanged {Media Rows : Type} claimed exported roster
    (read : Media -> option Rows) media :
  snd (inspect claimed exported roster read media) = media.
Proof. unfold inspect. destruct (claimed && exported && roster); reflexivity. Qed.

Theorem reported_rows_require_claim_and_exact_exported_roster {Media Rows : Type}
    claimed exported roster (read : Media -> option Rows) media rows :
  fst (inspect claimed exported roster read media) = Some rows ->
  claimed = true /\ exported = true /\ roster = true /\ read media = Some rows.
Proof. destruct claimed, exported, roster; cbn; intuition discriminate. Qed.

Print Assumptions listing_leaves_media_unchanged.
Print Assumptions reported_rows_require_claim_and_exact_exported_roster.

(* Collect each selected dataset's verified inventory before printing any rows. *)
Fixpoint collect {Dataset Row : Type} (read : Dataset -> option (list Row))
    (datasets : list Dataset) : option (list Row) :=
  match datasets with
  | nil => Some nil
  | dataset :: remaining =>
      match read dataset, collect read remaining with
      | Some rows, Some rest => Some (rows ++ rest)
      | _, _ => None
      end
  end.

Theorem complete_inventory_requires_every_read {Dataset Row : Type}
    (read : Dataset -> option (list Row)) datasets rows :
  collect read datasets = Some rows ->
  forall dataset, In dataset datasets -> exists verified, read dataset = Some verified.
Proof.
  revert rows.
  induction datasets as [|first rest IH]; intros rows verified dataset membership.
  - inversion membership.
  - cbn in verified. destruct (read first) as [first_rows|] eqn:first_read;
      destruct (collect read rest) as [rest_rows|] eqn:rest_read; try discriminate.
    destruct membership as [same|later].
    + subst. eauto.
    + eapply IH; eauto.
Qed.

Print Assumptions complete_inventory_requires_every_read.

(* Canonical listing verifies the selected member and root before reporting
   inventory. Refusal preserves the requested format without adding rows. *)
Inductive CanonicalListReport (Rows : Type) :=
| VerifiedInventory (rows : Rows)
| JsonRefusal
| TextRefusal.

Definition canonical_list_report {Rows : Type} (json : bool) (verified : option Rows)
    : CanonicalListReport Rows :=
  match verified with
  | Some rows => VerifiedInventory Rows rows
  | None => if json then JsonRefusal Rows else TextRefusal Rows
  end.

Theorem canonical_json_refusal_has_no_inventory {Rows : Type} :
  canonical_list_report true (@None Rows) = JsonRefusal Rows.
Proof. reflexivity. Qed.

Theorem canonical_inventory_requires_verification {Rows : Type} json verified (rows : Rows) :
  canonical_list_report json verified = VerifiedInventory Rows rows -> verified = Some rows.
Proof. destruct verified, json; cbn; congruence. Qed.

Print Assumptions canonical_json_refusal_has_no_inventory.
Print Assumptions canonical_inventory_requires_verification.

(* The same claim spans a mounted export, not just snapshot lookup. It
   excludes writers until the reader stops; no persistent hold is needed. *)
Definition export_claim (mounted admitted : bool) := mounted && admitted.
Definition writer_allowed mounted admitted := negb (export_claim mounted admitted).

Theorem mounted_export_excludes_writer admitted :
  export_claim true admitted = true -> writer_allowed true admitted = false.
Proof. unfold writer_allowed. intros H. now rewrite H. Qed.

Theorem finished_export_releases_claim admitted : writer_allowed false admitted = true.
Proof. reflexivity. Qed.

Print Assumptions mounted_export_excludes_writer.
Print Assumptions finished_export_releases_claim.

(* A requested export may prepare its mount directory only once the mounted
   source's authentication and retained snapshot lookup have succeeded. *)
Definition prepare_export_directory mounting authenticated retained : bool :=
  mounting && authenticated && retained.

Theorem refused_snapshot_export_keeps_directory mounting authenticated retained :
  authenticated = false \/ retained = false ->
  prepare_export_directory mounting authenticated retained = false.
Proof. destruct mounting, authenticated, retained; simpl; intuition discriminate. Qed.

Print Assumptions refused_snapshot_export_keeps_directory.

(* The directory observation is made before FUSE mount. The caller must
   keep the namespace stable until the kernel attaches the session. *)
Definition admit_snapshot_mount mounting authenticated retained plain empty mounted :=
  prepare_export_directory mounting authenticated retained && plain && empty && negb mounted.

Theorem occupied_snapshot_destination_refuses_mount mounting authenticated retained plain empty mounted :
  empty = false \/ mounted = true ->
  admit_snapshot_mount mounting authenticated retained plain empty mounted = false.
Proof. destruct mounting, authenticated, retained, plain, empty, mounted; cbn; intuition discriminate. Qed.

Theorem authenticated_snapshot_can_mount_an_empty_destination :
  admit_snapshot_mount true true true true true false = true.
Proof. reflexivity. Qed.

(* The live owner receives the operation but not the explicit member paths.
   Discovery contributes at most one selected leaf for each supplied path. *)
Definition route_explicit_snapshot reachable disjoint (supplied selected : nat) :=
  reachable && disjoint && Nat.eqb supplied selected.

Theorem no_snapshot_route_with_an_unused_path reachable disjoint supplied selected :
  selected < supplied -> route_explicit_snapshot reachable disjoint supplied selected = false.
Proof.
  destruct reachable, disjoint; simpl; try reflexivity.
  intro H. apply Nat.eqb_neq. intros ->. now apply Nat.lt_irrefl in H.
Qed.

Theorem no_snapshot_route_with_overlapping_members reachable supplied selected :
  route_explicit_snapshot reachable false supplied selected = false.
Proof. destruct reachable; reflexivity. Qed.

Theorem snapshot_route_accepts_a_disjoint_exact_selection count :
  route_explicit_snapshot true true count count = true.
Proof. simpl. apply Nat.eqb_refl. Qed.

(* Check the complete roster at discovery and again with the read-only
   members retained under the claim. Discovery alone cannot admit a mount. *)
Definition admits_snapshot_mount discovered complete claimed exported : bool :=
  discovered && complete && claimed && exported.

Theorem snapshot_mount_requires_held_complete_exported_roster discovered complete claimed exported :
  admits_snapshot_mount discovered complete claimed exported = true ->
  discovered = true /\ complete = true /\ claimed = true /\ exported = true.
Proof. destruct discovered, complete, claimed, exported; simpl; intuition discriminate. Qed.

Print Assumptions snapshot_mount_requires_held_complete_exported_roster.

(* Snapshot names are local to the authenticated filesystem, not the Pool. *)
Definition admits_snapshot_source (requested opened : nat) (retained : bool) :=
  Nat.eqb requested opened && retained.

Theorem same_name_in_another_filesystem_cannot_admit_export requested opened :
  requested <> opened -> admits_snapshot_source requested opened true = false.
Proof. intro H. unfold admits_snapshot_source. now apply Nat.eqb_neq in H; rewrite H. Qed.

Print Assumptions same_name_in_another_filesystem_cannot_admit_export.

(* Extraction owns its bytes before releasing the source's claim. Output
   publishes only after successful full read and successful claim release. *)
Definition admits_offline_extract_output read_complete claim_released destination_free : bool :=
  read_complete && claim_released && destination_free.

Theorem offline_extract_cannot_publish_after_read_or_release_failure read_complete claim_released free :
  read_complete = false \/ claim_released = false ->
  admits_offline_extract_output read_complete claim_released free = false.
Proof. destruct read_complete, claim_released, free; simpl; intuition discriminate. Qed.

Print Assumptions offline_extract_cannot_publish_after_read_or_release_failure.

(* Stdout has no destination pathname; even its first byte is gated on the
   complete source read and successful claim release. *)
Theorem offline_extract_stdout_requires_read_and_release read_complete claim_released :
  admits_offline_extract_output read_complete claim_released true = true ->
  read_complete = true /\ claim_released = true.
Proof. destruct read_complete, claim_released; simpl; intuition discriminate. Qed.

Print Assumptions offline_extract_stdout_requires_read_and_release.

(* Route only with supported feature words from the very same selected
   labels that identify the Pool. Name-only routing has no supplied labels. *)
Definition route_explicit_snapshot_with_features supported reachable disjoint supplied selected :=
  supported && route_explicit_snapshot reachable disjoint supplied selected.

Theorem unsupported_selected_snapshot_features_deny_routing reachable disjoint supplied selected :
  route_explicit_snapshot_with_features false reachable disjoint supplied selected = false.
Proof. reflexivity. Qed.

Theorem supported_snapshot_features_preserve_existing_admission reachable disjoint supplied selected :
  route_explicit_snapshot_with_features true reachable disjoint supplied selected =
  route_explicit_snapshot reachable disjoint supplied selected.
Proof. reflexivity. Qed.

(* Each successful stage step advances by at most one payload window. A
   failed copy does not produce a stage that is eligible for publication. *)
Definition extract_window (bound remaining : nat) := Nat.min bound remaining.

Theorem staged_extract_window_is_bounded bound remaining :
  extract_window bound remaining <= bound.
Proof. apply Nat.le_min_l. Qed.

Theorem staged_extract_window_stops_at_end bound remaining :
  extract_window bound remaining <= remaining.
Proof. apply Nat.le_min_r. Qed.

Print Assumptions staged_extract_window_is_bounded.
Print Assumptions staged_extract_window_stops_at_end.

(* An understood feature bit does not admit an unsupported transform or an
   invalid layout from the same label selection. Both paths use preflight. *)
Definition admits_snapshot_media encrypted layout_valid (actual declared : nat) : bool :=
  negb encrypted && layout_valid && (declared <=? actual).

Definition route_userspace_snapshot encrypted layout_valid actual declared supported reachable disjoint supplied selected :=
  admits_snapshot_media encrypted layout_valid actual declared &&
    route_explicit_snapshot_with_features supported reachable disjoint supplied selected.

Theorem unsupported_snapshot_transform_denies_routing layout_valid actual declared supported reachable disjoint supplied selected :
  route_userspace_snapshot true layout_valid actual declared supported reachable disjoint supplied selected = false.
Proof. reflexivity. Qed.

Theorem invalid_snapshot_layout_denies_preflight encrypted actual declared :
  admits_snapshot_media encrypted false actual declared = false.
Proof. now destruct encrypted. Qed.

Theorem shortened_snapshot_member_denies_preflight encrypted layout_valid actual declared :
  actual < declared -> admits_snapshot_media encrypted layout_valid actual declared = false.
Proof.
  intro short. apply Nat.leb_gt in short.
  unfold admits_snapshot_media. now rewrite short, Bool.andb_false_r.
Qed.

Print Assumptions shortened_snapshot_member_denies_preflight.

(* The same selected labels must agree before routing or opening offline. *)
Definition admits_snapshot_member_agreement commit_groups feature_words device_classes pool_states lifecycle :=
  commit_groups && feature_words && device_classes && pool_states && lifecycle.

Theorem admitted_snapshot_members_agree commit_groups feature_words device_classes pool_states lifecycle :
  admits_snapshot_member_agreement commit_groups feature_words device_classes pool_states lifecycle = true ->
  commit_groups = true /\ feature_words = true /\ device_classes = true /\
  pool_states = true /\ lifecycle = true.
Proof. destruct commit_groups, feature_words, device_classes, pool_states, lifecycle; simpl; intuition discriminate. Qed.

Print Assumptions admitted_snapshot_members_agree.

(* An authenticated reference supplies data; an absent or explicit hole
   supplies only zeros. Setting the staged length preserves trailing holes. *)
Definition extract_byte (stored : option nat) :=
  match stored with Some byte => byte | None => 0 end.

Theorem sparse_extract_matches_dense_at_offset (stored : option nat) :
  (match stored with Some _ => extract_byte stored | None => 0 end) = extract_byte stored.
Proof. now destruct stored. Qed.

Definition staged_extract_length (_last_write retained_length : nat) := retained_length.

Theorem sparse_extract_keeps_trailing_hole last_write retained_length :
  staged_extract_length last_write retained_length = retained_length.
Proof. reflexivity. Qed.

Print Assumptions sparse_extract_matches_dense_at_offset.
Print Assumptions sparse_extract_keeps_trailing_hole.

(* The complete exported report combines authenticated filesystem rows.
   None represents refusal rather than an empty filesystem's report. *)
Definition exported_hold_inventory {Row : Type} (reports : list (option (list Row))) :=
  fold_right (fun report rest =>
    match report, rest with
    | Some rows, Some more => Some (rows ++ more)
    | _, _ => None
    end) (Some nil) reports.

Theorem exported_hold_inventory_never_reports_a_partial_result {Row : Type}
    (reports : list (option (list Row))) :
  In None reports -> exported_hold_inventory reports = None.
Proof.
  induction reports as [|[rows|] rest IH]; simpl; [contradiction| |reflexivity].
  intros [impossible|refused]; [discriminate|now rewrite (IH refused)].
Qed.

Print Assumptions exported_hold_inventory_never_reports_a_partial_result.

(* One row is read from the selected authenticated filesystem. Zero is a
   valid count, not the sentinel for a missing snapshot or unavailable root. *)
Definition exported_hold_lookup (authenticated : bool) (selected : option nat) :=
  if authenticated then selected else None.

Theorem exported_hold_lookup_requires_authentication auth selected count :
  exported_hold_lookup auth selected = Some count -> auth = true /\ selected = Some count.
Proof. destruct auth; simpl; [intuition|discriminate]. Qed.

Theorem exported_hold_lookup_preserves_zero : exported_hold_lookup true (Some 0) = Some 0.
Proof. reflexivity. Qed.

Print Assumptions exported_hold_lookup_requires_authentication.
Print Assumptions exported_hold_lookup_preserves_zero.
