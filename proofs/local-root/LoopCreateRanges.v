(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)

(* Linux supplies the backing inode identity of the open loop device and its
   byte offset. A partition's start is relative to that loop. The adapter
   checks all additions and gives the existing sorted-range check half-open
   spans in backing coordinates. This models neither concurrent changes by
   a privileged administrator nor identities under arbitrary block stacks. *)
Definition backing_start (loop_offset partition_start : nat) :=
  loop_offset + partition_start.

Definition backing_end (loop_offset partition_start size : nat) :=
  backing_start loop_offset partition_start + size.

Definition before end_of_first start_of_second := end_of_first <= start_of_second.

Theorem one_loop_preserves_order offset a b :
  before a b <-> before (backing_start offset a) (backing_start offset b).
Proof.
  unfold before, backing_start. induction offset as [|offset [F G]]; simpl.
  - split; exact (fun h => h).
  - split.
    + intro H. apply le_n_S. exact (F H).
    + intro H. apply G. apply le_S_n. exact H.
Qed.

(* The adapter sorts by backing start; no same-backing member can be admitted
   when the first ends after the second starts. The ordering assumption is
   supplied by the existing sorted check, not by the loop device numbers. *)
Definition admitted (same_backing : bool) (first_end second_start : nat) :=
  if same_backing then Nat.leb first_end second_start else true.

Lemma leb_sound a b : Nat.leb a b = true -> a <= b.
Proof.
  revert b. induction a as [|a IH]; intros [|b] H; simpl in H.
  - constructor.
  - induction b; [constructor; constructor | constructor; assumption].
  - discriminate.
  - apply le_n_S. apply IH. exact H.
Qed.

Theorem admission_excludes_overlap a_off a_start a_size b_off b_start :
  admitted true (backing_end a_off a_start a_size)
                (backing_start b_off b_start) = true ->
  before (backing_end a_off a_start a_size) (backing_start b_off b_start).
Proof. unfold admitted, before. apply leb_sound. Qed.

Example two_overlapping_loop_mappings_refuse :
  admitted true (backing_end 0 1 4) (backing_start 3 1) = false.
Proof. reflexivity. Qed.

Example adjacent_loop_mappings_are_disjoint :
  admitted true (backing_end 0 1 4) (backing_start 5 0) = true.
Proof. reflexivity. Qed.

Print Assumptions one_loop_preserves_order.
Print Assumptions admission_excludes_overlap.

(* Label evidence remains reportable, but a segment root is not reported
   from overlapping retained ranges. This uses the same backing coordinates
   and sorted-order assumption as the member admission check. *)
Definition diagnostic_segment_root {Root : Type} same_backing first_end second_start
    (checked_root : option Root) :=
  if admitted same_backing first_end second_start then checked_root else None.

Theorem reported_segment_root_excludes_overlap {Root : Type} a_off a_start a_size b_off b_start
    checked (root : Root) :
  diagnostic_segment_root true (backing_end a_off a_start a_size)
    (backing_start b_off b_start) checked = Some root ->
  before (backing_end a_off a_start a_size) (backing_start b_off b_start).
Proof.
  unfold diagnostic_segment_root.
  destruct (admitted true (backing_end a_off a_start a_size)
    (backing_start b_off b_start)) eqn:E; [| discriminate].
  intros _. now apply admission_excludes_overlap in E.
Qed.

Print Assumptions reported_segment_root_excludes_overlap.

(* Before durable lifecycle evidence or initialization, check the candidate
   against every present member, including the predecessor being replaced.
   During exact resume the runtime may already hold the candidate; check all
   other retained members, not the candidate against itself. Exact durable
   identity and the existence/absence of a predecessor are separate checks. *)
Record member_span := span { backing : nat; start : nat; stop : nat }.

Definition separate (a b : member_span) : bool :=
  if Nat.eqb (backing a) (backing b) then
    if Nat.leb (stop a) (start b) then true else Nat.leb (stop b) (start a)
  else true.

Fixpoint all_separate (a : member_span) (present : list member_span) : bool :=
  match present with
  | nil => true
  | cons b rest => if separate a b then all_separate a rest else false
  end.

Inductive retained (b : member_span) : list member_span -> Prop :=
| here rest : retained b (cons b rest)
| later other rest : retained b rest -> retained b (cons other rest).

Lemma backing_eqb_reflexive n : Nat.eqb n n = true.
Proof. induction n as [|n IH]; simpl; [reflexivity | exact IH]. Qed.

Lemma same_backing_separation a b :
  backing a = backing b -> separate a b = true ->
  stop a <= start b \/ stop b <= start a.
Proof.
  intros H E. unfold separate in E. rewrite H in E.
  rewrite backing_eqb_reflexive in E. destruct (Nat.leb (stop a) (start b)) eqn:L.
  - left. exact (leb_sound _ _ L).
  - right. exact (leb_sound _ _ E).
Qed.

Theorem no_lifecycle_admission_over_retained_bytes a b present :
  backing a = backing b -> retained b present -> all_separate a present = true ->
  stop a <= start b \/ stop b <= start a.
Proof.
  intros H M. induction M as [rest | other rest M IH]; simpl.
  - destruct (separate a b) eqn:E; [intros _; exact (same_backing_separation _ _ H E) | discriminate].
  - destruct (separate a other); [exact IH | discriminate].
Qed.

(* Only the accepted transition can authorize lifecycle writes. The separate
   evidence/blankness gate models an already authenticated resume or fresh
   candidate passing the existing Store scan; neither can bypass separation. *)
Definition authorize_lifecycle (existing_gate : bool) a present :=
  if all_separate a present then existing_gate else false.

Theorem overlapping_candidate_cannot_authorize_lifecycle a b present gate :
  backing a = backing b -> retained b present ->
  ~ stop a <= start b -> ~ stop b <= start a ->
  authorize_lifecycle gate a present = false.
Proof.
  intros H M L R. unfold authorize_lifecycle.
  destruct (all_separate a present) eqn:E; [| reflexivity].
  destruct (no_lifecycle_admission_over_retained_bytes _ _ _ H M E) as [F|F].
  - contradiction.
  - contradiction.
Qed.

Example overlap_at_a_reserved_window_blocks_even_with_identity :
  authorize_lifecycle true (span 1 1 5) (cons (span 2 0 4) (cons (span 1 4 8) nil)) = false.
Proof. reflexivity. Qed.

Example adjacent_candidate_can_pass_fresh_or_resume_gate :
  authorize_lifecycle true (span 1 0 4) (cons (span 1 4 8) nil) = true.
Proof. reflexivity. Qed.

Print Assumptions no_lifecycle_admission_over_retained_bytes.
Print Assumptions overlapping_candidate_cannot_authorize_lifecycle.

(* The ordinary mounted drain may write even on a clean owner. A fresh
   candidate must pass the geometry check before that drain; later sync or
   receipt failures cannot retroactively make an overlapping candidate valid. *)
Inductive mounted_replacement_step :=
| DrainPredecessor
| PublishReplacementIdentity
| InitializeCandidate.

Definition fresh_mounted_replacement a present (drain_ok : bool) :=
  if all_separate a present then
    cons DrainPredecessor
      (if drain_ok then cons PublishReplacementIdentity (cons InitializeCandidate nil) else nil)
  else nil.

Theorem overlapping_candidate_cannot_drain_mounted_owner a b present drain_ok :
  backing a = backing b -> retained b present ->
  ~ stop a <= start b -> ~ stop b <= start a ->
  fresh_mounted_replacement a present drain_ok = nil.
Proof.
  intros H M L R. unfold fresh_mounted_replacement.
  destruct (all_separate a present) eqn:E; [| reflexivity].
  destruct (no_lifecycle_admission_over_retained_bytes _ _ _ H M E) as [F|F].
  - contradiction.
  - contradiction.
Qed.

Example disjoint_fresh_candidate_keeps_the_drain_before_publication :
  fresh_mounted_replacement (span 1 0 4) (cons (span 1 4 8) nil) true =
  cons DrainPredecessor (cons PublishReplacementIdentity (cons InitializeCandidate nil)).
Proof. reflexivity. Qed.

Print Assumptions overlapping_candidate_cannot_drain_mounted_owner.

(* Disk labels establish the selected roster, not the physical separation
   of its opened members. Discovery can report labels without ownership.
   Import must admit the complete set of present ranges before it can take
   ownership; valid labels or read-only mode cannot waive separation. *)
Fixpoint separate_members (present : list member_span) : bool :=
  match present with
  | nil => true
  | cons a rest => if all_separate a rest then separate_members rest else false
  end.

Inductive pair_in_open_set (a b : member_span) : list member_span -> Prop :=
| pair_here rest : retained b rest -> pair_in_open_set a b (cons a rest)
| pair_later other rest : pair_in_open_set a b rest -> pair_in_open_set a b (cons other rest).

Lemma admitted_import_members_are_disjoint a b present :
  pair_in_open_set a b present -> backing a = backing b -> separate_members present = true ->
  stop a <= start b \/ stop b <= start a.
Proof.
  intros P H. induction P as [rest M | other rest P IH]; simpl.
  - destruct (all_separate a rest) eqn:E; [| discriminate].
    intros _. exact (no_lifecycle_admission_over_retained_bytes _ _ _ H M E).
  - destruct (all_separate other rest); [exact IH | discriminate].
Qed.

Inductive import_transition := ClaimOwner | ActivateLabels.
Definition import_effects present (labels_valid read_only : bool) :=
  if separate_members present then
    if labels_valid then cons ClaimOwner (if read_only then nil else cons ActivateLabels nil) else nil
  else nil.

Theorem overlapping_import_members_cannot_claim_or_activate a b present labels_valid read_only :
  pair_in_open_set a b present -> backing a = backing b ->
  ~ stop a <= start b -> ~ stop b <= start a ->
  import_effects present labels_valid read_only = nil.
Proof.
  intros P H L R. unfold import_effects.
  destruct (separate_members present) eqn:E; [| reflexivity].
  destruct (admitted_import_members_are_disjoint _ _ _ P H E) as [F|F].
  - contradiction.
  - contradiction.
Qed.

Example nonoverlapping_present_subset_can_take_read_only_ownership :
  import_effects (cons (span 1 4 8) nil) true true = cons ClaimOwner nil.
Proof. reflexivity. Qed.

Example adjacent_import_members_can_activate :
  import_effects (cons (span 1 0 4) (cons (span 1 4 8) nil)) true false =
  cons ClaimOwner (cons ActivateLabels nil).
Proof. reflexivity. Qed.

Print Assumptions admitted_import_members_are_disjoint.
Print Assumptions overlapping_import_members_cannot_claim_or_activate.

(* The launcher checks ranges before preparing the mountpoint. Foreground
   import also checks before creating runtime state. Neither preflight admits
   the handles later opened for custody. *)
Definition import_member_ranges_allow_setup := separate_members.

Theorem overlapping_import_members_deny_setup a b present :
  pair_in_open_set a b present -> backing a = backing b ->
  ~ stop a <= start b -> ~ stop b <= start a ->
  import_member_ranges_allow_setup present = false.
Proof.
  intros P H L R. unfold import_member_ranges_allow_setup.
  destruct (separate_members present) eqn:E; [| reflexivity].
  destruct (admitted_import_members_are_disjoint _ _ _ P H E); contradiction.
Qed.

Print Assumptions overlapping_import_members_deny_setup.

(* Returning an existing owner's receipt does not take a new claim, but
   the opened inputs must be disjoint and cover their declared capacity. *)
Definition live_import_receipt present (reachable capacity_fits : bool) :=
  if separate_members present then if capacity_fits then reachable else false else false.

Theorem overlapping_import_members_cannot_reuse_owner a b present reachable capacity_fits :
  pair_in_open_set a b present -> backing a = backing b ->
  ~ stop a <= start b -> ~ stop b <= start a ->
  live_import_receipt present reachable capacity_fits = false.
Proof.
  intros P H L R. unfold live_import_receipt.
  destruct (separate_members present) eqn:E; [| reflexivity].
  destruct (admitted_import_members_are_disjoint _ _ _ P H E) as [F|F]; contradiction.
Qed.

Theorem short_import_member_cannot_reuse_owner present reachable :
  live_import_receipt present reachable false = false.
Proof. unfold live_import_receipt. destruct (separate_members present); reflexivity. Qed.

Print Assumptions overlapping_import_members_cannot_reuse_owner.
Print Assumptions short_import_member_cannot_reuse_owner.

(* Label administration holds the existing exact Pool exclusion, then
   checks the same opened members it will use for writes. An idempotent
   force-export still writes labels; neither force nor zeroing waives
   admission. This models admission, not failure during either family. *)
Require Import Bool.

Inductive label_action :=
| ExportLabels (exact_uuid force : bool)
| DestroyLabels (exact_uuid exported complete zero : bool).
Inductive label_effect := PublishExport | PublishTombstones | ZeroLabelAreas.

Definition label_effects present (owns_pool : bool) action :=
  if owns_pool then
    if separate_members present then
      match action with
      | ExportLabels exact_uuid _ => if exact_uuid then cons PublishExport nil else nil
      | DestroyLabels exact_uuid exported complete zero =>
          if andb exact_uuid (andb exported complete) then
            cons PublishTombstones (if zero then cons ZeroLabelAreas nil else nil)
          else nil
      end
    else nil
  else nil.

Theorem overlapping_members_cannot_mutate_labels a b present owns_pool action :
  pair_in_open_set a b present -> backing a = backing b ->
  ~ stop a <= start b -> ~ stop b <= start a ->
  label_effects present owns_pool action = nil.
Proof.
  intros P H L R. unfold label_effects. destruct owns_pool; [| reflexivity].
  destruct (separate_members present) eqn:E; [| reflexivity].
  destruct (admitted_import_members_are_disjoint _ _ _ P H E) as [F|F]; contradiction.
Qed.

Example adjacent_members_can_be_destroyed_with_exclusion :
  label_effects (cons (span 1 0 4) (cons (span 1 4 8) nil)) true (DestroyLabels true true true true)
  = cons PublishTombstones (cons ZeroLabelAreas nil).
Proof. reflexivity. Qed.

Example force_export_cannot_bypass_exclusion :
  label_effects (cons (span 1 0 4) nil) false (ExportLabels true true) = nil.
Proof. reflexivity. Qed.

Print Assumptions overlapping_members_cannot_mutate_labels.

(* The adapter claims the UUID selected by the command and verifies that
   the opened roster belongs to it. Force can change no part of admission. *)
Theorem export_label_effect_requires_exact_pool present owns_pool exact_uuid force :
  label_effects present owns_pool (ExportLabels exact_uuid force) <> nil ->
  owns_pool = true /\ separate_members present = true /\ exact_uuid = true.
Proof.
  unfold label_effects.
  destruct owns_pool, (separate_members present), exact_uuid;
    simpl; intuition congruence.
Qed.

Print Assumptions export_label_effect_requires_exact_pool.


(* The adapter compares the operator's UUID to the assembly under custody,
   then reads the opened members. The complete predicate includes that all
   exact members are present and all opened labels are exported. *)
Theorem destroy_label_effect_requires_confirmed_exported_roster
    present owns_pool exact_uuid exported complete zero :
  label_effects present owns_pool (DestroyLabels exact_uuid exported complete zero) <> nil ->
  owns_pool = true /\ separate_members present = true /\
  exact_uuid = true /\ exported = true /\ complete = true.
Proof.
  unfold label_effects.
  destruct owns_pool, (separate_members present), exact_uuid, exported, complete;
    simpl; intuition congruence.
Qed.

Print Assumptions destroy_label_effect_requires_confirmed_exported_roster.
