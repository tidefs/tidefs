(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lia List.

(* JSON inventory and live mutation requests are emitted only after all of
   their path arguments have an exact encoding. *)
Section ExactPathEncoding.
  Context {path json_path : Type}.
  Variable encode_exact : path -> option json_path.

  Fixpoint encode_paths (paths : list path) : option (list json_path) :=
    match paths with
    | nil => Some nil
    | p :: rest =>
        match encode_exact p, encode_paths rest with
        | Some exact, Some rows => Some (exact :: rows)
        | _, _ => None
        end
    end.

  Theorem unrepresentable_path_refuses_entire_message paths p :
    In p paths -> encode_exact p = None -> encode_paths paths = None.
  Proof.
    induction paths as [|first rest IH]; simpl; [tauto |].
    intros [<- | Present] Refused.
    - now rewrite Refused.
    - rewrite (IH Present Refused). now destruct (encode_exact first).
  Qed.
End ExactPathEncoding.

(* The existing topology/lifecycle selector chooses a copy for a path or
   excludes the path. This model checks only the projection of that choice. *)
Section Views.
  Context {copy entry offset : Type}.
  Variables to_entry : copy -> entry.
  Variables to_offset : copy -> offset.

  Definition views (selected : option copy) :=
    (option_map to_entry selected, option_map to_offset selected).

  Theorem selected_entry_and_offset_use_one_copy selected e o :
    views selected = (Some e, Some o) ->
    exists c, selected = Some c /\ e = to_entry c /\ o = to_offset c.
  Proof.
    destruct selected as [c|]; simpl; [|discriminate].
    intros [= <- <-]. now exists c.
  Qed.

  Theorem omitted_member_gets_neither_projection : views None = (None, None).
  Proof. reflexivity. Qed.
End Views.

(* An already selected complete family takes precedence. Without one,
   compare the whole ordered roster (including absence) within each Pool. *)
Section FallbackRoster.
  Context {roster copy : Type}.
  Variable equal_rosters : option roster -> option roster -> bool.

  Definition select_with_fallback (complete : option (list copy))
      (reference : option roster) (evidence : list (option roster))
      (fallback : list copy) : option (list copy) :=
    match complete with
    | Some selected => Some selected
    | None => if forallb (equal_rosters reference) evidence then Some fallback else None
    end.

  Theorem conflicting_roster_refuses_fallback reference evidence fallback other :
    In other evidence -> equal_rosters reference other = false ->
    select_with_fallback None reference evidence fallback = None.
  Proof.
    intros Present Different. unfold select_with_fallback.
    destruct (forallb (equal_rosters reference) evidence) eqn:Agrees; [|reflexivity].
    apply forallb_forall with (x := other) in Agrees; congruence.
  Qed.

  Theorem complete_family_takes_precedence selected reference evidence fallback :
    select_with_fallback (Some selected) reference evidence fallback = Some selected.
  Proof. reflexivity. Qed.
End FallbackRoster.

(* Each eligible member has one Pool identity across its verified copies.
   Only that Pool's members can influence its complete or fallback choice. *)
Section DiagnosticPoolScope.
  Context {member selection : Type}.
  Variable belongs : member -> bool.
  Variable select : list member -> option selection.

  Definition inspect_pool members := select (filter belongs members).

  Theorem unrelated_members_do_not_change_diagnostic_selection members others :
    Forall (fun m => belongs m = false) others ->
    inspect_pool (members ++ others) = inspect_pool members.
  Proof.
    intros Unrelated.
    assert (filter belongs others = nil) as Empty.
    { induction Unrelated as [|m tail Outside _ IH]; simpl; [reflexivity|].
      now rewrite Outside, IH. }
    unfold inspect_pool. now rewrite filter_app, Empty, app_nil_r.
  Qed.

  Theorem unrelated_member_insert_does_not_change_selection before after other :
    belongs other = false ->
    inspect_pool (before ++ other :: after) = inspect_pool (before ++ after).
  Proof.
    intros Outside. unfold inspect_pool. rewrite !filter_app. simpl. now rewrite Outside.
  Qed.
End DiagnosticPoolScope.

Print Assumptions unrelated_members_do_not_change_diagnostic_selection.
Print Assumptions unrelated_member_insert_does_not_change_selection.

(* A selected label and its open member are one observation. The path is
   only a display name once the member has been opened. *)
Section RetainedSegmentEvidence.
  Context {member label root : Type}.
  Variable read_root : member -> label -> option root.

  Definition inspect_selected (selected : member * label) :=
    read_root (fst selected) (snd selected).

  Theorem retained_segment_read_uses_selected_member_and_label
      initial chosen other_label replacement reported :
    read_root replacement other_label <> Some reported ->
    inspect_selected (initial, chosen) = Some reported ->
    read_root initial chosen = Some reported /\
    inspect_selected (replacement, other_label) <> Some reported.
  Proof. unfold inspect_selected. simpl. auto. Qed.
End RetainedSegmentEvidence.

Print Assumptions retained_segment_read_uses_selected_member_and_label.

(* A retained member can lose its tail while its first label and root table
   remain readable. Readable root bytes alone do not admit that member. *)
Definition segment_diagnostic_capacity_admitted (declared observed : nat) :=
  Nat.leb declared observed.

Theorem short_member_refuses_diagnostic_root declared observed :
  observed < declared -> segment_diagnostic_capacity_admitted declared observed = false.
Proof. unfold segment_diagnostic_capacity_admitted. apply Nat.leb_gt. Qed.

Print Assumptions short_member_refuses_diagnostic_root.

(* The diagnostic path map may name only one observation per input key,
   independently of whether that key resolves to the same backing twice. *)
Definition diagnostic_path_admitted (seen : list nat) key :=
  negb (existsb (Nat.eqb key) seen).

Theorem repeated_diagnostic_path_denies_retention seen key :
  In key seen -> diagnostic_path_admitted seen key = false.
Proof.
  intro Hin. unfold diagnostic_path_admitted.
  assert (existsb (Nat.eqb key) seen = true) as Seen.
  { apply existsb_exists. exists key. now rewrite Nat.eqb_refl. }
  now rewrite Seen.
Qed.

Print Assumptions repeated_diagnostic_path_denies_retention.

(* Label inventory can describe a Pool that the current reader cannot interpret.
   Only agreeing, supported feature words permit a deeper diagnostic read. *)
Definition diagnostic_features_admitted agree supported := andb agree supported.

Theorem diagnostic_root_read_requires_feature_agreement_and_support agree supported :
  diagnostic_features_admitted agree supported = true ->
  agree = true /\ supported = true.
Proof. apply Bool.andb_true_iff. Qed.

Print Assumptions diagnostic_root_read_requires_feature_agreement_and_support.

(* Only a verified copy of the selected member and topology can contradict
   its persistent incompatibility word. A torn copy supplies no evidence. *)
Definition redundant_feature_conflict verified same_authority equal_incompat :=
  andb verified (andb same_authority (negb equal_incompat)).

Theorem verified_redundant_incompat_disagreement_refuses :
  redundant_feature_conflict true true false = true.
Proof. reflexivity. Qed.

Theorem torn_or_unrelated_copy_cannot_refuse_features verified authority equal_incompat :
  verified = false \/ authority = false ->
  redundant_feature_conflict verified authority equal_incompat = false.
Proof. intros [-> | ->]; [reflexivity | now destruct verified]. Qed.

(* A failed selection contributes no evidence and leaves the other Pool
   results in place. Input identity must already be unambiguous. *)
Section DiagnosticPoolFailures.
  Context {evidence : Type}.

  Fixpoint selected_evidence (outcomes : list (option evidence)) : list evidence :=
    match outcomes with
    | nil => nil
    | None :: rest => selected_evidence rest
    | Some found :: rest => found :: selected_evidence rest
    end.

  Theorem failed_selection_preserves_sibling_evidence before after :
    selected_evidence (before ++ None :: after) = selected_evidence (before ++ after).
  Proof. induction before as [|[found|] rest IH]; simpl; now try rewrite IH. Qed.
End DiagnosticPoolFailures.

Print Assumptions failed_selection_preserves_sibling_evidence.

(* An omitted input is not evidence about a named Pool, but it does make
   the aggregate report incomplete even when every reported Pool succeeds. *)
Definition diagnostic_scan_available pools_available omitted :=
  andb pools_available (Nat.eqb omitted 0).

Theorem available_diagnostic_scan_has_no_omitted_input pools_available omitted :
  diagnostic_scan_available pools_available omitted = true -> omitted = 0.
Proof.
  unfold diagnostic_scan_available. rewrite Bool.andb_true_iff.
  intros [_ Complete]. now apply Nat.eqb_eq in Complete.
Qed.

Print Assumptions available_diagnostic_scan_has_no_omitted_input.

(* Assembly uses one name only if every selected member of the Pool agrees.
   Selection of the copies precedes this check. *)
Section AssemblyName.
  Context {name : Type}.
  Variable same_name : name -> name -> bool.

  Definition assembled_name (first : name) (others : list name) : option name :=
    if forallb (same_name first) others then Some first else None.

  Theorem conflicting_selected_name_refuses_assembly first others other :
    In other others -> same_name first other = false ->
    assembled_name first others = None.
  Proof.
    intros Present Different. unfold assembled_name.
    destruct (forallb (same_name first) others) eqn:Agrees; [|reflexivity].
    apply forallb_forall with (x := other) in Agrees; congruence.
  Qed.
End AssemblyName.

(* A member is unlabeled only after every applicable copy was inspected.
   A location beyond the measured member length is not an applicable read. *)
Section ReadEvidence.
  Context {copy : Type}.

  Inductive observation :=
  | ReadFailed
  | UnsupportedLabelVersion (version : nat)
  | CorruptTopologyRoster
  | Inspected (value : option copy).

  Fixpoint inspected_copies (reads : list observation) : option (list copy) :=
    match reads with
    | nil => Some nil
    | ReadFailed :: _ | UnsupportedLabelVersion _ :: _ | CorruptTopologyRoster :: _ => None
    | Inspected value :: rest =>
        option_map (fun copies => match value with
                                   | Some c => c :: copies
                                   | None => copies
                                   end) (inspected_copies rest)
    end.

  Theorem failed_read_never_yields_an_inventory reads :
    In ReadFailed reads -> inspected_copies reads = None.
  Proof.
    induction reads as [|[|version | | value] rest IH]; simpl; [tauto | auto | auto | auto |].
    destruct 1 as [H | H]; [discriminate H | now rewrite (IH H)].
  Qed.

  Theorem unsupported_version_never_yields_an_inventory reads version :
    In (UnsupportedLabelVersion version) reads -> inspected_copies reads = None.
  Proof.
    induction reads as [|[|other | | value] rest IH]; simpl; [tauto | auto | auto | auto |].
    destruct 1 as [H | H]; [discriminate H | now rewrite (IH H)].
  Qed.

  Theorem corrupt_topology_roster_never_yields_an_inventory reads :
    In CorruptTopologyRoster reads -> inspected_copies reads = None.
  Proof.
    induction reads as [|[|version | | value] rest IH]; simpl; [tauto | auto | auto | auto |].
    destruct 1 as [H | H]; [discriminate H | now rewrite (IH H)].
  Qed.

  Theorem blank_primary_preserves_readable_backup c :
    inspected_copies (Inspected None :: Inspected (Some c) :: nil) =
    Some (c :: nil).
  Proof. reflexivity. Qed.
End ReadEvidence.

(* The decoder does not know which member or copy supplied its bytes. The
   reader adds that context to a refusal without changing the decision. *)
Section ExtensionRefusal.
  Context {member offset reason copy : Type}.

  Definition locate_extension_error (path : member) (at_byte : offset)
      (decoded : reason + copy) : (member * offset * reason) + copy :=
    match decoded with
    | inl why => inl (path, at_byte, why)
    | inr selected => inr selected
    end.

  Theorem extension_refusal_preserves_source path at_byte why :
    locate_extension_error path at_byte (inl why) = inl (path, at_byte, why).
  Proof. reflexivity. Qed.

  Theorem extension_success_unchanged path at_byte selected :
    locate_extension_error path at_byte (inr selected) = inr selected.
  Proof. reflexivity. Qed.
End ExtensionRefusal.

Section PathAdmission.
  Inductive backing := RegularFile | BlockDevice | NonMember.

  Definition supported_backing (kind : backing) :=
    match kind with
    | RegularFile | BlockDevice => true
    | NonMember => false
    end.

  (* The path check prevents opening known non-members. The descriptor
     check prevents reading a different, unsupported object after lookup. *)
  Definition label_read_admitted path_kind opened_kind :=
    andb (supported_backing path_kind) (supported_backing opened_kind).

  Theorem nonmember_path_cannot_authorize_label_read opened_kind :
    label_read_admitted NonMember opened_kind = false.
  Proof. reflexivity. Qed.

  Theorem nonmember_descriptor_cannot_authorize_label_read path_kind :
    label_read_admitted path_kind NonMember = false.
  Proof. now destruct path_kind. Qed.
End PathAdmission.

Section DistinctBackings.
  Context {identity : Type}.
  Variable same : identity -> identity -> bool.
  Hypothesis same_reflexive : forall id, same id id = true.

  Fixpoint distinct_backings (ids : list identity) : bool :=
    match ids with
    | nil => true
    | id :: rest => andb (negb (existsb (same id) rest)) (distinct_backings rest)
    end.

  Theorem repeated_backing_refuses_selection first id rest :
    In id rest -> distinct_backings (first ++ id :: rest) = false.
  Proof.
    intros H. induction first as [|other prefix IH]; simpl.
    - assert (existsb (same id) rest = true) as Same.
      { apply existsb_exists. exists id. now split. }
      now rewrite Same.
    - rewrite IH. now destruct (existsb (same other) (prefix ++ id :: rest)).
  Qed.
End DistinctBackings.

Section AssemblyIdentity.
  Context {member index guid : Type}.
  Variable index_of : member -> index.
  Variable guid_of : member -> guid.
  Variable same_index : index -> index -> bool.
  Variable same_guid : guid -> guid -> bool.
  Hypothesis index_reflexive : forall id, same_index id id = true.
  Hypothesis guid_reflexive : forall id, same_guid id id = true.

  Definition assembly_identity_admitted (members : list member) :=
    andb (distinct_backings same_index (map index_of members))
         (distinct_backings same_guid (map guid_of members)).

  Theorem repeated_member_index_refuses_assembly first m rest :
    In (index_of m) (map index_of rest) ->
    assembly_identity_admitted (first ++ m :: rest) = false.
  Proof.
    intros H. unfold assembly_identity_admitted. rewrite map_app. simpl.
    now rewrite (repeated_backing_refuses_selection same_index index_reflexive _ _ _ H).
  Qed.

  Theorem repeated_member_guid_refuses_assembly first m rest :
    In (guid_of m) (map guid_of rest) ->
    assembly_identity_admitted (first ++ m :: rest) = false.
  Proof.
    intros H. unfold assembly_identity_admitted. rewrite (map_app guid_of). simpl.
    rewrite (repeated_backing_refuses_selection same_guid guid_reflexive _ _ _ H).
    now destruct (distinct_backings same_index (map index_of (first ++ m :: rest))).
  Qed.

  (* Even a locatable root is not diagnostic evidence for a rejected
     roster. The CLI separately requires agreeing Exported labels. *)
  Definition reports_offline_root (assembled located : bool) :=
    andb assembled located.

  Theorem reported_offline_root_needs_accepted_roster assembled located :
    reports_offline_root assembled located = true -> assembled = true.
  Proof. unfold reports_offline_root. now rewrite Bool.andb_true_iff; intros []. Qed.
End AssemblyIdentity.

(* A system-area candidate gets its entry count and offset from the same
   bytes as the checked header. A segment footer has its own check. *)
Definition system_area_root_admitted header_valid entry_valid :=
  andb header_valid entry_valid.

Theorem invalid_system_area_header_denies_root_evidence entry_valid :
  system_area_root_admitted false entry_valid = false.
Proof. reflexivity. Qed.

Print Assumptions invalid_system_area_header_denies_root_evidence.

(* A merged inventory does not make one member's byte offsets meaningful on
   another. A checked footer must also identify the segment that located it. *)
Definition segment_footer_admitted same_member sealed entry_valid same_segment :=
  andb same_member (andb sealed (andb entry_valid same_segment)).

Theorem admitted_segment_footer_comes_from_table_member same_member sealed entry_valid same_segment :
  segment_footer_admitted same_member sealed entry_valid same_segment = true -> same_member = true.
Proof. unfold segment_footer_admitted. now rewrite Bool.andb_true_iff; intros []. Qed.

Theorem mismatched_segment_footer_does_not_contribute same_member sealed entry_valid :
  segment_footer_admitted same_member sealed entry_valid false = false.
Proof. unfold segment_footer_admitted. now rewrite !Bool.andb_false_r. Qed.

Print Assumptions admitted_segment_footer_comes_from_table_member.
Print Assumptions mismatched_segment_footer_does_not_contribute.

(* Check the complete footer interval before converting it to a disk seek. *)
Definition segment_footer_offset max_offset base size width :=
  if andb (Nat.leb width size) (Nat.leb (base + size) max_offset)
  then Some (base + size - width) else None.

Theorem segment_footer_offset_stays_in_segment max_offset base size width offset :
  segment_footer_offset max_offset base size width = Some offset ->
  base <= offset /\ offset + width = base + size /\ base + size <= max_offset.
Proof.
  unfold segment_footer_offset.
  destruct (Nat.leb width size) eqn:HasRoom;
    destruct (Nat.leb (base + size) max_offset) eqn:EndFits; simpl; try discriminate.
  intros [= <-]. apply Nat.leb_le in HasRoom. apply Nat.leb_le in EndFits. lia.
Qed.

Print Assumptions segment_footer_offset_stays_in_segment.

(* The complete declared table must fit before any entry is read. *)
Definition segment_table_fits area header count width :=
  Nat.leb (header + count * width) area.

Theorem admitted_segment_table_entry_fits area header count width index :
  segment_table_fits area header count width = true -> index < count ->
  header + (S index) * width <= area.
Proof.
  unfold segment_table_fits. intros Fits Index.
  apply Nat.leb_le in Fits.
  pose proof (Nat.mul_le_mono_r (S index) count width Index). lia.
Qed.

Print Assumptions admitted_segment_table_entry_fits.

(* Within one member table, a repeated ID must agree on every field
   used to locate the footer; the last row cannot override the first. *)
Definition same_segment_rows_admitted same_id same_descriptor :=
  orb (negb same_id) same_descriptor.

Theorem conflicting_same_segment_rows_refuse_table :
  same_segment_rows_admitted true false = false.
Proof. reflexivity. Qed.

Print Assumptions conflicting_same_segment_rows_refuse_table.

(* The complete root table must fit the declared and opened extent. An
   individually readable prefix does not validate the enclosing table. *)
Definition system_root_table_fits device base area start count width :=
  andb (Nat.leb (base + area) device) (Nat.leb (start + count * width) area).

Theorem admitted_system_root_entry_fits device base area start count width index :
  system_root_table_fits device base area start count width = true -> index < count ->
  base + start + (S index) * width <= device.
Proof.
  unfold system_root_table_fits. rewrite Bool.andb_true_iff.
  intros [Extent Table] Index; apply Nat.leb_le in Extent, Table.
  pose proof (Nat.mul_le_mono_r (S index) count width Index). lia.
Qed.

Print Assumptions admitted_system_root_entry_fits.

(* Among checked records, a newer transaction replaces all older evidence.
   Two object IDs at the same highest transaction make that choice ambiguous. *)
Definition observe_root (current : nat * nat * bool) (txg object : nat) :=
  let '(highest, chosen, ambiguous) := current in
  match Nat.compare txg highest with
  | Lt => current
  | Eq => (highest, chosen, orb ambiguous (negb (Nat.eqb chosen object)))
  | Gt => (txg, object, false)
  end.

Theorem equal_txg_different_objects_disagree txg first second :
  first <> second -> observe_root (txg, first, false) txg second = (txg, first, true).
Proof.
  intros Different. unfold observe_root. rewrite Nat.compare_refl.
  now apply Nat.eqb_neq in Different; rewrite Different.
Qed.

Theorem later_root_supersedes_conflict previous first txg object :
  previous < txg -> observe_root (previous, first, true) txg object = (txg, object, false).
Proof. intros Later. unfold observe_root. now apply Nat.compare_gt_iff in Later; rewrite Later. Qed.

Print Assumptions equal_txg_different_objects_disagree.
Print Assumptions later_root_supersedes_conflict.

Section AssemblyBounds.
  (* The label layout supplies the bound. Count is checked before work
     proportional to the declared roster, including missing-index output. *)
  Definition assembly_count_admitted max_count count :=
    andb (Nat.ltb 0 count) (Nat.leb count max_count).

  Theorem admitted_count_bounds_roster_enumeration max_count count :
    assembly_count_admitted max_count count = true ->
    0 < count /\ length (seq 0 count) <= max_count.
  Proof.
    unfold assembly_count_admitted. rewrite Bool.andb_true_iff, length_seq.
    intros [Positive Bounded]. split; [now apply Nat.ltb_lt | now apply Nat.leb_le].
  Qed.

  Definition assembly_indices_admitted count indices :=
    forallb (fun index => Nat.ltb index count) indices.

  Theorem admitted_indices_belong_to_declared_roster count indices index :
    assembly_indices_admitted count indices = true ->
    In index indices -> index < count.
  Proof.
    unfold assembly_indices_admitted. rewrite forallb_forall.
    intros H Present. apply Nat.ltb_lt. now apply H.
  Qed.

  Theorem full_admitted_roster_has_no_missing_index count indices :
    assembly_indices_admitted count indices = true ->
    NoDup indices -> length indices = count ->
    incl (seq 0 count) indices.
  Proof.
    intros Admitted Unique Length. apply NoDup_length_incl; [exact Unique | |].
    - now rewrite length_seq, Length.
    - intros index Present. apply in_seq. simpl. split; [apply Nat.le_0_l |].
      now apply (admitted_indices_belong_to_declared_roster count indices index).
  Qed.
End AssemblyBounds.

Section LabelReport.
  Context {copy : Type}.

  Inductive report :=
  | NoLabel
  | InvalidLabel
  | ExcludedFromTopology
  | VerifiedLabel (selected : copy).

  Definition label_report (selected : option copy) (readable rejected_copy : bool) :=
    match selected with
    | Some c => VerifiedLabel c
    | None => if readable then ExcludedFromTopology
              else if rejected_copy then InvalidLabel else NoLabel
    end.

  Theorem rejected_copy_does_not_report_blank :
    label_report None false true = InvalidLabel.
  Proof. reflexivity. Qed.

  Theorem rejected_copy_cannot_change_verified_identity selected readable rejected_copy :
    label_report (Some selected) readable rejected_copy = VerifiedLabel selected.
  Proof. reflexivity. Qed.

  Definition verified_name (copy_bytes : copy) (valid_name : bool) : option copy :=
    if valid_name then Some copy_bytes else None.

  Theorem malformed_pool_name_does_not_supply_identity_or_mask_fallback bad fallback :
    label_report (verified_name bad false) false true = InvalidLabel /\
    label_report (Some fallback) true true = VerifiedLabel fallback.
  Proof. split; reflexivity. Qed.

  (* A short image cannot supply a selected copy, but a full magic
     signature is evidence of a rejected copy rather than absence. *)
  Theorem short_image_reports_truncation_only_with_full_magic magic_present :
    label_report None false magic_present =
    (if magic_present then InvalidLabel else NoLabel).
  Proof. reflexivity. Qed.

  Theorem excluded_member_reports_neither_blank_nor_selected_identity rejected_copy :
    label_report None true rejected_copy = ExcludedFromTopology /\
    views (fun c : copy => c) (fun c => c) None = (None, None).
  Proof. split; reflexivity. Qed.
End LabelReport.

(* Discovery selects the claim UUID. Evidence under an operator's Pool name
   also requires the name on the roster reopened under that claim. *)
Definition named_inspection_admitted requested admitted same_uuid :=
  andb same_uuid (Nat.eqb requested admitted).

Theorem offline_inspection_requires_the_admitted_name requested admitted same_uuid :
  named_inspection_admitted requested admitted same_uuid = true -> requested = admitted.
Proof. unfold named_inspection_admitted. destruct same_uuid; simpl; try discriminate.
  apply Nat.eqb_eq. Qed.

Print Assumptions offline_inspection_requires_the_admitted_name.

(* In text inventory an unsafe field is rendered on the same line in a
   quoted form, disjoint from the plain representation of printable fields.
   Escaping individual bytes is the renderer's responsibility. *)
Section TextInventory.
  Context {field : Type}.
  Inductive displayed_field := Plain (value : field) | Quoted (value : field).

  Definition show_field (plain : bool) (value : field) : displayed_field :=
    if plain then Plain value else Quoted value.

  Theorem ambiguous_field_never_uses_plain_text raw printable :
    show_field false raw <> show_field true printable.
  Proof. discriminate. Qed.

  Theorem quoted_fields_keep_distinct_values x y :
    show_field false x = show_field false y -> x = y.
  Proof. intros H. now inversion H. Qed.
End TextInventory.

(* The standalone scanner enumerates only when --devices was omitted.
   A supplied list must parse to at least one path. Opening the paths comes
   later; a failed open is a report row, not a change of scope. *)
Section StandaloneScanScope.
  Context {path : Type}.

  Inductive scan_scope := Enumerate | Explicit (paths : list path).

  Definition select_scan_scope (supplied : option (option (list path)))
      : option scan_scope :=
    match supplied with
    | None => Some Enumerate
    | Some (Some (p :: rest)) => Some (Explicit (p :: rest))
    | _ => None
    end.

  Theorem scan_enumeration_requires_omitted_list supplied :
    select_scan_scope supplied = Some Enumerate <-> supplied = None.
  Proof. destruct supplied as [[[|p rest]|]|]; simpl; split; congruence. Qed.

  Theorem scan_preserves_supplied_paths first rest :
    select_scan_scope (Some (Some (first :: rest))) =
      Some (Explicit (first :: rest)).
  Proof. reflexivity. Qed.

  Theorem scan_refuses_invalid_or_empty_list :
    select_scan_scope (Some None) = None /\
    select_scan_scope (Some (Some nil)) = None.
  Proof. auto. Qed.
End StandaloneScanScope.

Print Assumptions scan_enumeration_requires_omitted_list.
Print Assumptions scan_preserves_supplied_paths.
Print Assumptions scan_refuses_invalid_or_empty_list.
