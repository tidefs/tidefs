(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* Only explicitly classified, current-value-only metadata may omit older
   versions: reclaim rows with settled authority and the local commit-group
   anchor with a current value. Other families can be selected by filesystem
   recovery or Pool member repair. Exact pins and pending reclaim authorities
   override the family rule. The selector protocol is abstracted by the set
   of images still admissible after interruption, not the contents of volatile
   memory. The durable predecessor replay and I/O checks are assumptions. *)
Record allocation := {
  birth : nat;
  current_value_only : bool;
  current : bool;
  held : bool;
}.
Definition retained r := negb (current_value_only r && negb (current r) && negb (held r)).
Definition project image := filter retained image.

Lemma omitted_is_unheld_superseded_metadata image r :
  In r image -> ~ In r (project image) ->
  current_value_only r = true /\ current r = false /\ held r = false.
Proof.
  intros H No. unfold project in No.
  assert (R : retained r = false).
  { destruct (retained r) eqn:E; auto. exfalso. apply No. now apply filter_In. }
  unfold retained in R. destruct (current_value_only r), (current r), (held r); easy.
Qed.

Theorem projected_current_lookup image r :
  In r (project image) /\ current r = true <-> In r image /\ current r = true.
Proof.
  unfold project. rewrite filter_In. split; [tauto|].
  intros [H C]; repeat split; auto. unfold retained. rewrite C. now destruct (current_value_only r).
Qed.

Inductive publication := Prepared | OneSelector | BothSelectors.
Definition recoverable phase image :=
  match phase with
  | Prepared => [image]
  | OneSelector => [image; project image]
  | BothSelectors => [project image]
  end.
Definition running phase image :=
  match phase with BothSelectors => project image | _ => image end.

Theorem exact_reader_survives_each_cut phase image r :
  In r image -> (held r = true \/ current r = true \/ current_value_only r = false) ->
  forall choice, In choice (recoverable phase image) -> In r choice.
Proof.
  intros H P choice C.
  assert (K : In r (project image)).
  { unfold project. apply filter_In. split; auto. unfold retained.
    destruct P as [P|[P|P]]; rewrite P; now destruct (current_value_only r), (current r). }
  destruct phase; simpl in C; intuition congruence.
Qed.

Theorem installed_omission_requires_both phase image r :
  In r image -> ~ In r (running phase image) -> phase = BothSelectors.
Proof. destruct phase; simpl; tauto. Qed.

Theorem projection_does_not_authorize_reusing_a_birth image floor r :
  Forall (fun old => birth old < floor) image -> In r (project image) -> birth r < floor.
Proof.
  intros F H. unfold project in H. apply filter_In in H as [I _].
  now apply Forall_forall with (x := r) in F.
Qed.

(* Before the successor Pool root is selected the predecessor key is
   current. After selection it can still be a snapshot source. Candidate
   discovery (including a durable queue written before selection) supplies
   neither fact; the consumer subtracts all exact selected root edges. *)
Definition may_omit_semantic_root (candidate current snapshot_source : bool) :=
  candidate && negb current && negb snapshot_source.

Theorem semantic_root_omission_excludes_current_and_snapshot candidate current snapshot :
  may_omit_semantic_root candidate current snapshot = true ->
  candidate = true /\ current = false /\ snapshot = false.
Proof. now destruct candidate, current, snapshot. Qed.

Theorem same_durable_candidate_is_safe_across_publication chosen snapshot :
  let current := negb chosen in
  (chosen = false \/ snapshot = true) ->
  may_omit_semantic_root true current snapshot = false.
Proof. simpl. destruct chosen, snapshot; intuition discriminate. Qed.

Print Assumptions semantic_root_omission_excludes_current_and_snapshot.
Print Assumptions same_durable_candidate_is_safe_across_publication.

Module FixedWorkspace.

Record span := Span { start : nat; width : nat }.

Definition disjoint a b :=
  (start a + width a <=? start b) || (start b + width b <=? start a).

Definition funds_reclaim (image_bytes unheld : nat) scratch returning protected :=
  (0 <? image_bytes) && (image_bytes <=? width scratch) &&
  (width scratch <=? unheld) && disjoint scratch returning &&
  forallb (disjoint scratch) protected.

Theorem the_predicted_return_does_not_fund_scratch bytes unheld scratch returning protected :
  funds_reclaim bytes unheld scratch returning protected = true -> bytes <= unheld.
Proof.
  unfold funds_reclaim. rewrite !andb_true_iff.
  intros ((((_ & Fits) & Budget) & _) & _).
  apply Nat.leb_le in Fits, Budget. lia.
Qed.

Lemma disjoint_excludes_shared_byte a b at_byte :
  disjoint a b = true -> start a <= at_byte < start a + width a ->
  ~ (start b <= at_byte < start b + width b).
Proof.
  unfold disjoint. rewrite orb_true_iff. intros [Before | After] InA InB.
  - apply Nat.leb_le in Before. lia.
  - apply Nat.leb_le in After. lia.
Qed.

(* This is a geometry observation, not a reservation. The append span
   includes the unwritten suffix of the selected window. *)
Definition observes_exclusion settled scratch append metadata retained :=
  settled && disjoint scratch append && disjoint scratch metadata &&
  forallb (disjoint scratch) retained.

Theorem observed_workspace_is_outside_the_entire_append_window settled scratch append metadata retained at_byte :
  observes_exclusion settled scratch append metadata retained = true ->
  start scratch <= at_byte < start scratch + width scratch ->
  ~ (start append <= at_byte < start append + width append).
Proof.
  unfold observes_exclusion. rewrite !andb_true_iff. intros [[[_ H] _] _].
  now apply disjoint_excludes_shared_byte.
Qed.

Theorem observed_workspace_requires_settled_authority scratch append metadata retained :
  observes_exclusion false scratch append metadata retained = false.
Proof. reflexivity. Qed.

Print Assumptions observed_workspace_is_outside_the_entire_append_window.
Print Assumptions observed_workspace_requires_settled_authority.

(* Installing the fixture is separate. Ordinary checkpoint succession
   carries the same reservation, and all placements avoid it. *)
Definition preserves_hold held next append metadata copies :=
  (start held =? start next) && (width held =? width next) &&
  observes_exclusion true held append metadata copies.

Theorem successor_carries_hold_and_avoids_it held next append metadata copies :
  preserves_hold held next append metadata copies = true ->
  held = next /\ disjoint held append = true /\ disjoint held metadata = true /\
  forall copy, In copy copies -> disjoint held copy = true.
Proof.
  unfold preserves_hold, observes_exclusion; rewrite !andb_true_iff.
  intros [[S W] [[[_ A] M] C]].
  apply Nat.eqb_eq in S, W. split.
  - destruct held, next; simpl in *; congruence.
  - repeat split; try assumption. exact (proj1 (forallb_forall _ _) C).
Qed.

Print Assumptions successor_carries_hold_and_avoids_it.

Definition matches_installed_hold settled (installed : option span) (proposed : span) :=
  match installed with
  | Some held => settled && (start held =? start proposed) && (width held =? width proposed)
  | None => false
  end.

Theorem inspection_requires_the_exact_settled_hold settled installed proposed :
  matches_installed_hold settled installed proposed = true ->
  installed = Some proposed /\ settled = true.
Proof.
  destruct installed as [held|]; simpl; try discriminate.
  rewrite !andb_true_iff, !Nat.eqb_eq. intros [[H S] W]. split; [|exact H].
  destruct held, proposed; simpl in *; congruence.
Qed.

Print Assumptions inspection_requires_the_exact_settled_hold.

(* Startup reads the selected inventory before creating a writable owner.
   A hold cannot be consumed by incidental receipt or deletion recovery. *)
Definition admits_ordinary_writer (installed : option span) :=
  match installed with Some _ => false | None => true end.

Theorem ordinary_writer_requires_no_selected_hold installed :
  admits_ordinary_writer installed = true -> installed = None.
Proof. destruct installed; simpl; congruence. Qed.

Print Assumptions ordinary_writer_requires_no_selected_hold.

Theorem staging_cannot_write_into_the_return bytes unheld scratch returning protected at_byte :
  funds_reclaim bytes unheld scratch returning protected = true ->
  start scratch <= at_byte < start scratch + width scratch ->
  ~ (start returning <= at_byte < start returning + width returning).
Proof.
  unfold funds_reclaim. rewrite !andb_true_iff. intros [[_ Separate] _].
  now apply disjoint_excludes_shared_byte.
Qed.

Theorem staging_avoids_every_protected_span bytes unheld scratch returning protected at_byte held :
  funds_reclaim bytes unheld scratch returning protected = true -> In held protected ->
  start scratch <= at_byte < start scratch + width scratch ->
  ~ (start held <= at_byte < start held + width held).
Proof.
  unfold funds_reclaim. rewrite !andb_true_iff. intros [_ Separate] InHeld.
  apply forallb_forall with (x := held) in Separate; [|exact InHeld].
  now apply disjoint_excludes_shared_byte.
Qed.

(* A split may be resolvable by repair, but until then the old allocation
   view may survive and the new image may already be reachable. *)
Inductive observed := OldSettled | Split | ReclaimSettled | Unproved.

Definition may_stage view quote_exact custody_ended :=
  match view with
  | OldSettled => quote_exact && custody_ended
  | _ => false
  end.

Theorem recovery_does_not_restage_a_reachable_image view exact ended :
  may_stage view exact ended = true -> view = OldSettled.
Proof. destruct view; simpl; congruence. Qed.

Definition may_return view completion_exact custody_ended unpinned window_exact :=
  match view with
  | ReclaimSettled => completion_exact && custody_ended && unpinned && window_exact
  | _ => false
  end.

Theorem return_needs_settled_window_and_no_pin view exact ended unpinned window :
  may_return view exact ended unpinned window = true ->
  view = ReclaimSettled /\ exact = true /\ ended = true /\ unpinned = true /\ window = true.
Proof.
  destruct view; simpl; try discriminate.
  rewrite !andb_true_iff. tauto.
Qed.

(* The returned range contributes to exactly one admission ledger. *)
Inductive disposition := Unavailable | AppendWindow | ProtectedWorkspace.

Definition credit (bytes : nat) where_to :=
  match where_to with
  | Unavailable => (0, 0)
  | AppendWindow => (bytes, 0)
  | ProtectedWorkspace => (0, bytes)
  end.

Theorem return_does_not_fund_two_owners bytes where_to :
  let '(append, workspace) := credit bytes where_to in append + workspace <= bytes.
Proof. destruct where_to; simpl; lia. Qed.

Print Assumptions the_predicted_return_does_not_fund_scratch.
Print Assumptions staging_cannot_write_into_the_return.
Print Assumptions staging_avoids_every_protected_span.
Print Assumptions recovery_does_not_restage_a_reachable_image.
Print Assumptions return_needs_settled_window_and_no_pin.
Print Assumptions return_does_not_fund_two_owners.
End FixedWorkspace.

Module ClosedIngestProjection.

(* Exact rows include address, width, checksum, and selection kind; birth
   is member-scoped. The writer has already authenticated the dead set
   against all live closures and pins. Selection does not decide liveness. *)
Record row := Row { birth : nat; key : nat; exact_row : nat }.

Definition omitted dead r := existsb (Nat.eqb (birth r)) dead.
Definition project dead rows := filter (fun r => negb (omitted dead r)) rows.

Theorem projection_keeps_exactly_the_non_dead_rows dead rows r :
  In r (project dead rows) <-> In r rows /\ ~ In (birth r) dead.
Proof.
  unfold project, omitted. rewrite filter_In, negb_true_iff.
  assert (Exists : existsb (Nat.eqb (birth r)) dead = true <-> In (birth r) dead).
  { rewrite existsb_exists. setoid_rewrite Nat.eqb_eq. split.
    - intros [x [I <-]]. exact I.
    - intro I. exists (birth r). auto. }
  destruct (existsb (Nat.eqb (birth r)) dead); simpl in *; intuition discriminate.
Qed.

Example projection_omits_a_birth_not_every_row_with_the_same_key :
  project [7] [Row 7 11 31; Row 8 11 57; Row 9 13 74] =
  [Row 8 11 57; Row 9 13 74].
Proof. reflexivity. Qed.

(* The inline commitment omits only the two checksums that would depend on
   the completing root itself. Row shape stands for the encoded location,
   length and kind, and the identity is the exact key/birth pair. *)
Record wire_row := WireRow {
  identity : nat * nat;
  shape : nat;
  checksum : nat
}.

Definition same_birth (a b : nat * nat) :=
  (fst a =? fst b) && (snd a =? snd b).

Definition self_row root receipt r :=
  same_birth (identity r) root || same_birth (identity r) receipt.

Definition mask_self_checksum root receipt r :=
  if self_row root receipt r then WireRow (identity r) (shape r) 0 else r.

Theorem projection_masks_no_identity_or_shape root receipt r :
  identity (mask_self_checksum root receipt r) = identity r /\
  shape (mask_self_checksum root receipt r) = shape r.
Proof. unfold mask_self_checksum. destruct (self_row root receipt r); auto. Qed.

Theorem projection_masks_only_the_two_named_checksums root receipt r :
  checksum (mask_self_checksum root receipt r) <> checksum r ->
  identity r = root \/ identity r = receipt.
Proof.
  unfold mask_self_checksum. destruct (self_row root receipt r) eqn:E; [|tauto].
  intros _. unfold self_row, same_birth in E.
  apply orb_true_iff in E. destruct (identity r), root, receipt.
  simpl in *. rewrite !andb_true_iff, !Nat.eqb_eq in E.
  destruct E as [[-> ->] | [-> ->]]; auto.
Qed.

Example a_different_birth_for_the_same_key_is_not_masked :
  mask_self_checksum (2, 7) (3, 8) (WireRow (2, 6) 10 99) = WireRow (2, 6) 10 99.
Proof. reflexivity. Qed.

(* The seal is an abstract identity of the masked projected inventory.
   Recovery must also authenticate the original self rows. *)
Record expected := Expect {
  projected_seal : nat;
  completing_receipt : nat;
  next_birth : nat
}.

Definition accepts expected reclaim_image seal receipt frontier settled geometry self_rows :=
  reclaim_image && (seal =? projected_seal expected) &&
  (receipt =? completing_receipt expected) && (frontier =? next_birth expected) &&
  settled && geometry && self_rows.

Theorem recovery_requires_projection_and_the_unmasked_completion
    expected reclaim_image seal receipt frontier settled geometry self_rows :
  accepts expected reclaim_image seal receipt frontier settled geometry self_rows = true ->
  reclaim_image = true /\ seal = projected_seal expected /\ receipt = completing_receipt expected /\
  frontier = next_birth expected /\ settled = true /\ geometry = true /\ self_rows = true.
Proof. unfold accepts. rewrite !andb_true_iff, !Nat.eqb_eq. tauto. Qed.

Example matching_projection_does_not_authorize_an_unchecked_completion :
  accepts (Expect 8 9 10) true 8 9 10 true true false = false.
Proof. reflexivity. Qed.

Example a_partially_installed_reclaim_cannot_expose_the_return :
  accepts (Expect 8 9 10) true 8 9 10 false true true = false.
Proof. reflexivity. Qed.

Print Assumptions projection_keeps_exactly_the_non_dead_rows.
Print Assumptions projection_masks_no_identity_or_shape.
Print Assumptions projection_masks_only_the_two_named_checksums.
Print Assumptions recovery_requires_projection_and_the_unmasked_completion.
End ClosedIngestProjection.

Module ClosedIngestStartup.

(* A settled pair means both copies have been read back. A surviving copy
   has an admissible mate to repair. Conflict includes any other valid
   choice and any observation for which repair authority is unavailable. *)
Inductive copies := Conflict | Survivor | Settled.
Inductive image := Ordinary | Held | Reclaim.
Inductive action := Refuse | RepairReceiptMate | RepairSpanMate | OpenTrialWindow.

Definition guarded img owns_exact_member exact_projection exact_completion receipts spans :=
  match img with
  | Reclaim =>
      if owns_exact_member && exact_projection && exact_completion then
        match receipts, spans with
        | Conflict, _ | _, Conflict => Refuse
        | Survivor, _ => RepairReceiptMate
        | Settled, Survivor => RepairSpanMate
        | Settled, Settled => OpenTrialWindow
        end
      else Refuse
  | _ => Refuse
  end.

Definition ordinary_open img := match img with Ordinary => true | _ => false end.

(* Read failure is not a decoded invalid copy. The predecessor case
   abstracts both generation adjacency and the exact authenticated pointer;
   its offset must also match the completion's assigned prepared metadata. *)
Inductive span_mate := Unread | Invalid | Equal | LinkedPredecessor | Other.
Inductive span_observation := MissingMate | SettledSpan | PredecessorMate.

Definition observe_reclaim_span img mate receipts retained exact_image unchanged :=
  match img, receipts with
  | Reclaim, Settled =>
      if retained && exact_image && unchanged then
        match mate with
        | Invalid => Some MissingMate
        | Equal => Some SettledSpan
        | LinkedPredecessor => Some PredecessorMate
        | _ => None
        end
      else None
  | _, _ => None
  end.

Theorem reclaim_span_observation_requires_retained_exact_authority
    img mate receipts retained exact_image unchanged evidence :
  observe_reclaim_span img mate receipts retained exact_image unchanged = Some evidence ->
  img = Reclaim /\ receipts = Settled /\ retained = true /\ exact_image = true /\ unchanged = true /\
  ((mate = Invalid /\ evidence = MissingMate) \/
   (mate = Equal /\ evidence = SettledSpan) \/
   (mate = LinkedPredecessor /\ evidence = PredecessorMate)).
Proof.
  destruct img, receipts, retained, exact_image, unchanged, mate;
    simpl; intuition congruence.
Qed.

(* Equality here stands for exact nonempty choice equality, including the
   receipt birth digest. It does not decode the typed completion. *)
Definition observes_pair normal_a normal_b witness frame root_birth receipt_birth :=
  (normal_a =? frame) && (normal_b =? frame) && (witness =? frame) &&
  (S root_birth =? receipt_birth).

Theorem observed_pair_agrees_with_both_normals_and_witness a b w frame root receipt :
  observes_pair a b w frame root receipt = true ->
  a = frame /\ b = frame /\ w = frame /\ S root = receipt.
Proof. unfold observes_pair. rewrite !andb_true_iff, !Nat.eqb_eq. tauto. Qed.

(* An expected choice includes generation, birth and digest, not a
   choice inferred from the candidate. Decoding and exact byte rechecks
   are separate: an unread slot is not invalid, and two invalid readings
   need not have the same bytes. *)
Inductive receipt_copy := ExactReceipt | InvalidReceipt | ConflictingReceipt | UnreadReceipt.

Definition compatible_receipt (slot : receipt_copy) :=
  match slot with ExactReceipt | InvalidReceipt => true | _ => false end.

Definition exact_receipt (slot : receipt_copy) :=
  match slot with ExactReceipt => true | _ => false end.

Definition observe_receipt_split known marked exact_frame unchanged (slots : list receipt_copy) :=
  known && marked && exact_frame && unchanged && (length slots =? 3) &&
  forallb compatible_receipt slots && existsb exact_receipt slots.

Theorem receipt_split_needs_independent_exact_survivor
    known marked exact_frame unchanged slots :
  observe_receipt_split known marked exact_frame unchanged slots = true ->
  known = true /\ marked = true /\ exact_frame = true /\ unchanged = true /\
  length slots = 3 /\ In ExactReceipt slots /\
  ~ In ConflictingReceipt slots /\ ~ In UnreadReceipt slots.
Proof.
  unfold observe_receipt_split. rewrite !andb_true_iff, Nat.eqb_eq.
  rewrite forallb_forall, existsb_exists.
  intros ((((((Hknown & Hmarked) & Hframe) & Hunchanged) & Hlen) & Hall) & Hex).
  destruct Hex as (slot & Hin & Hex); destruct slot; try discriminate.
  repeat split; auto; intro H; apply Hall in H; discriminate.
Qed.

(* The current marker's frame and its Pool identity have been verified
   before yielding the indexed birth and the retained placement ceiling. *)
Definition accepts_retained_ceiling marker root_birth receipt_generation :=
  match marker with
  | Some (marker_birth, ceiling) =>
      (marker_birth <? root_birth) && (0 <? receipt_generation) && (receipt_generation <=? ceiling)
  | None => false
  end.

Theorem reclaim_receipt_requires_retained_ceiling marker root generation :
  accepts_retained_ceiling marker root generation = true ->
  exists marker_birth ceiling,
    marker = Some (marker_birth, ceiling) /\ marker_birth < root /\
    0 < generation /\ generation <= ceiling.
Proof.
  destruct marker as [[marker_birth ceiling] |]; simpl; [|discriminate].
  rewrite !andb_true_iff, !Nat.ltb_lt, Nat.leb_le. firstorder.
Qed.

Theorem reclaim_cannot_fall_back_to_ordinary_open : ordinary_open Reclaim = false.
Proof. reflexivity. Qed.

Theorem open_trial_requires_exact_settled_authority img owns projection completion receipts spans :
  guarded img owns projection completion receipts spans = OpenTrialWindow ->
  img = Reclaim /\ owns = true /\ projection = true /\ completion = true /\
  receipts = Settled /\ spans = Settled.
Proof. destruct img, owns, projection, completion, receipts, spans; simpl; intuition discriminate. Qed.

Theorem span_repair_requires_settled_receipt img owns projection completion receipts spans :
  guarded img owns projection completion receipts spans = RepairSpanMate ->
  img = Reclaim /\ owns = true /\ projection = true /\ completion = true /\
  receipts = Settled /\ spans = Survivor.
Proof. destruct img, owns, projection, completion, receipts, spans; simpl; intuition discriminate. Qed.

Theorem receipt_repair_requires_a_verified_reclaim_survivor img owns projection completion receipts spans :
  guarded img owns projection completion receipts spans = RepairReceiptMate ->
  img = Reclaim /\ owns = true /\ projection = true /\ completion = true /\
  receipts = Survivor /\ spans <> Conflict.
Proof. destruct img, owns, projection, completion, receipts, spans; simpl; intuition discriminate. Qed.

Theorem a_conflicting_copy_prevents_either_repair owns projection completion receipts spans :
  receipts = Conflict \/ spans = Conflict ->
  guarded Reclaim owns projection completion receipts spans = Refuse.
Proof. destruct owns, projection, completion, receipts, spans; simpl; intuition discriminate. Qed.

Print Assumptions reclaim_cannot_fall_back_to_ordinary_open.
Print Assumptions reclaim_span_observation_requires_retained_exact_authority.
Print Assumptions observed_pair_agrees_with_both_normals_and_witness.
Print Assumptions receipt_split_needs_independent_exact_survivor.
Print Assumptions reclaim_receipt_requires_retained_ceiling.
Print Assumptions open_trial_requires_exact_settled_authority.
Print Assumptions span_repair_requires_settled_receipt.
Print Assumptions receipt_repair_requires_a_verified_reclaim_survivor.
Print Assumptions a_conflicting_copy_prevents_either_repair.
End ClosedIngestStartup.

Module ClosedIngestHandoff.

(* A natural stands for an exact span choice (generation and pointer).
   A handoff's parent is the exact immediately preceding choice from the
   checked descriptor. Invalid means the selector was read and failed
   authentication. An unread slot or an authenticated choice whose image
   cannot be verified supplies no repair destination. *)
Inductive span_copy := I2 (choice : nat) | I3 (choice parent : nat) | Invalid | Unavailable.
Inductive action := Refuse | RecoverI2 | VerifyI3BeforeRepair | Ordinary.

Definition open_window a b (ordinary_receipt_valid : bool) :=
  match a, b with
  | I3 x p, I3 y q =>
      if (x =? y) && (p =? q) && ordinary_receipt_valid then Ordinary else Refuse
  | I2 old, I3 _ parent | I3 _ parent, I2 old =>
      if old =? parent then VerifyI3BeforeRepair else Refuse
  | I3 _ _, Invalid | Invalid, I3 _ _ => VerifyI3BeforeRepair
  | I2 x, I2 y => if x =? y then RecoverI2 else Refuse
  | I2 _, Invalid | Invalid, I2 _ => RecoverI2
  | _, _ => Refuse
  end.

Theorem either_mixed_order_stays_guarded old new valid :
  open_window (I2 old) (I3 new old) valid = VerifyI3BeforeRepair /\
  open_window (I3 new old) (I2 old) valid = VerifyI3BeforeRepair.
Proof. simpl. rewrite Nat.eqb_refl. auto. Qed.

Theorem conflicting_mixed_choices_refuse old new parent valid :
  old <> parent ->
  open_window (I2 old) (I3 new parent) valid = Refuse /\
  open_window (I3 new parent) (I2 old) valid = Refuse.
Proof. intros H. apply Nat.eqb_neq in H. simpl. rewrite H. auto. Qed.

Theorem an_i3_copy_prevents_resuming_the_i2_trial new parent other valid :
  open_window (I3 new parent) other valid <> RecoverI2 /\
  open_window other (I3 new parent) valid <> RecoverI2.
Proof.
  destruct other as [old | other other_parent | |]; simpl;
    repeat (match goal with |- context [if ?c then _ else _] => destruct c end);
    intuition discriminate.
Qed.

Theorem an_unavailable_slot_never_authorizes_recovery other valid :
  open_window Unavailable other valid = Refuse /\
  open_window other Unavailable valid = Refuse.
Proof. destruct other; auto. Qed.

Theorem ordinary_admission_requires_both_handoff_copies a b valid :
  open_window a b valid = Ordinary ->
  exists choice parent, a = I3 choice parent /\ b = I3 choice parent /\ valid = true.
Proof.
  destruct a as [a | a p | |], b as [b | b q | |]; simpl;
    try (intros H; discriminate H);
    try (destruct (_ =? _); discriminate).
  destruct ((a =? b) && (p =? q) && valid) eqn:E; [intros _ | discriminate].
  rewrite !andb_true_iff, !Nat.eqb_eq in E.
  destruct E as [[-> ->] ->]. eauto.
Qed.

(* Receipt authority has two normal copies and a third witness. Count
   settlement only when all three match before publishing the handoff. *)
Definition may_stage exact_reclaim normal_a normal_b witness :=
  exact_reclaim && normal_a && normal_b && witness.

Theorem handoff_staging_requires_the_receipt_witness verified a b witness :
  may_stage verified a b witness = true -> witness = true.
Proof. unfold may_stage. rewrite !andb_true_iff. tauto. Qed.

Print Assumptions either_mixed_order_stays_guarded.
Print Assumptions conflicting_mixed_choices_refuse.
Print Assumptions an_i3_copy_prevents_resuming_the_i2_trial.
Print Assumptions an_unavailable_slot_never_authorizes_recovery.
Print Assumptions ordinary_admission_requires_both_handoff_copies.
Print Assumptions handoff_staging_requires_the_receipt_witness.
End ClosedIngestHandoff.
