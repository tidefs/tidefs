(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.

(* Acquisition and checkpoint compare/exchange the same state. A reader
   claims the idle generation it captured; checkpoint can only advance an
   idle generation. The generation does not wrap and only the owner can
   capture a new one. *)
Section Parked.
  Variable captured current : nat.
  Variable busy : bool.

  Definition accepts := Nat.eqb captured current && negb busy.
  Definition writer_advances := negb busy.

  Theorem old_plan_rejected_after_checkpoint :
    captured <= current -> Nat.eqb captured (S current) = false.
  Proof. intros. apply Nat.eqb_neq. lia. Qed.

  Theorem busy_reader_prevents_reuse : busy = true -> writer_advances = false.
  Proof. unfold writer_advances. intros ->. reflexivity. Qed.

  Theorem read_requires_captured_generation : accepts = true -> captured = current.
  Proof. unfold accepts. intros H. apply andb_true_iff in H as [E _]. now apply Nat.eqb_eq. Qed.
End Parked.

(* The idle protection walk mutates only its scratch cursor. Every step
   that may change the selected namespace or retire media revokes first. *)
Inductive idle_step := Plan | Handoff | Checkpoint.
Definition after_idle_step step (parked : bool) :=
  match step with Plan => parked | Handoff | Checkpoint => false end.

Theorem planning_keeps_read_admission parked : after_idle_step Plan parked = parked.
Proof. reflexivity. Qed.

Theorem reclaim_cannot_overlap_parked_admission step parked :
  step <> Plan -> after_idle_step step parked = false.
Proof. destruct step; simpl; congruence. Qed.

(* A child read may select a range after the root writer has entered its
   barrier. No offset or payload is selected at open. The read admits the
   current child view and holds the raw generation before it uses locations.
   This models admission; exact receipt and byte verification are separate. *)
Record child_read_stamp := ChildReadStamp {
  namespace_revision : nat;
  raw_generation : nat;
}.

Definition admit_child_read (published : option child_read_stamp)
    (current : child_read_stamp) (held : bool) : bool :=
  match published with
  | None => false
  | Some view =>
      Nat.eqb (namespace_revision view) (namespace_revision current) &&
      Nat.eqb (raw_generation view) (raw_generation current) && negb held
  end.

Theorem child_admission_uses_exact_view published current held :
  admit_child_read published current held = true ->
  published = Some current /\ held = false.
Proof.
  destruct published as [[revision raw]|], current as [revision' raw']; simpl;
    [|discriminate].
  intros H. apply andb_true_iff in H as [H idle].
  apply andb_true_iff in H as [R W].
  apply Nat.eqb_eq in R, W. apply negb_true_iff in idle.
  subst. now split.
Qed.

Theorem unrelated_root_barrier_allows_selection current :
  admit_child_read (Some current) current false = true.
Proof. destruct current; unfold admit_child_read; simpl; now rewrite !Nat.eqb_refl. Qed.

Theorem prior_child_rewrite_rejects_view revision raw :
  admit_child_read (Some (ChildReadStamp revision raw))
    (ChildReadStamp (S revision) raw) false = false.
Proof.
  unfold admit_child_read; simpl.
  assert (Nat.eqb revision (S revision) = false) as H by (apply Nat.eqb_neq; lia).
  now rewrite H.
Qed.

Theorem prior_rotation_rejects_view revision raw :
  admit_child_read (Some (ChildReadStamp revision raw))
    (ChildReadStamp revision (S raw)) false = false.
Proof.
  unfold admit_child_read; simpl.
  assert (Nat.eqb raw (S raw) = false) as H by (apply Nat.eqb_neq; lia).
  now rewrite H, Nat.eqb_refl.
Qed.

(* Acquisition and the start of a physical reuse transition both check the
   same raw state. A child mutation can advance its logical version while
   earlier reads retain their exact births, but cannot leave its old view
   available to a newly arriving read. *)
Record child_read_state := ChildReadState {
  current_stamp : child_read_stamp;
  published_stamp : option child_read_stamp;
  raw_held : bool;
}.

Inductive child_read_step : child_read_state -> child_read_state -> Prop :=
| root_write_step s : child_read_step s s
| observe_capacity s : child_read_step s s
| admit_step current published :
    admit_child_read published current false = true ->
    child_read_step (ChildReadState current published false)
      (ChildReadState current published true)
| end_read current published :
    child_read_step (ChildReadState current published true)
      (ChildReadState current published false)
| begin_rewrite revision raw published held :
    child_read_step (ChildReadState (ChildReadStamp revision raw) published held)
      (ChildReadState (ChildReadStamp (S revision) raw) None held)
| rotate_raw revision raw published :
    child_read_step (ChildReadState (ChildReadStamp revision raw) published false)
      (ChildReadState (ChildReadStamp revision (S raw)) None false)
| publish_child current held :
    child_read_step (ChildReadState current None held)
      (ChildReadState current (Some current) held).

Theorem no_rotation_in_a_held_step before after :
  child_read_step before after -> raw_held before = true ->
  raw_generation (current_stamp before) = raw_generation (current_stamp after).
Proof. destruct 1; simpl; congruence. Qed.

(* A trusted typed file mutation affects only the selected logical dataset.
   A global/uncertain mutation revokes regardless of dataset. Either way a
   physical handoff still follows the separate raw-generation rules. *)
Definition scoped_read_after_change (reader writer : nat) (scoped : bool)
    (view : option child_read_stamp) : option child_read_stamp :=
  if scoped && negb (Nat.eqb reader writer) then view else None.

Theorem sibling_write_keeps_exact_view reader writer view : reader <> writer ->
  scoped_read_after_change reader writer true view = view.
Proof. intro H. apply Nat.eqb_neq in H. unfold scoped_read_after_change. now rewrite H. Qed.

Theorem selected_dataset_write_withdraws_view dataset view :
  scoped_read_after_change dataset dataset true view = None.
Proof. unfold scoped_read_after_change. now rewrite Nat.eqb_refl. Qed.

Theorem unscoped_change_withdraws_view reader writer view :
  scoped_read_after_change reader writer false view = None.
Proof. reflexivity. Qed.

(* The per-dataset budget is smaller than the Pool budget. Reserving a
   second distinct inode leaves room for a different dataset. A dataset
   mutation withdraws every view with its dataset identity. *)
Definition dataset_view_count dataset (views : list (nat * nat)) :=
  length (filter (fun view => Nat.eqb (fst view) dataset) views).

Definition can_admit_file dataset inode (views : list (nat * nat)) :=
  (length views <? 3) && (dataset_view_count dataset views <? 2) &&
    negb (existsb (fun view => Nat.eqb (fst view) dataset && Nat.eqb (snd view) inode) views).

Theorem two_file_views_leave_sibling_credit dataset other inode first second :
  dataset <> other -> can_admit_file other inode ((dataset, first) :: (dataset, second) :: nil) = true.
Proof.
  intro H. apply Nat.eqb_neq in H. unfold can_admit_file, dataset_view_count.
  cbn. now rewrite H.
Qed.

Definition withdraw_dataset_views dataset (views : list (nat * nat)) :=
  filter (fun view => negb (Nat.eqb (fst view) dataset)) views.

Theorem mutation_withdraws_all_dataset_views dataset inode views :
  ~ In (dataset, inode) (withdraw_dataset_views dataset views).
Proof.
  unfold withdraw_dataset_views. intro H. apply filter_In in H as [_ H].
  cbn in H. now rewrite Nat.eqb_refl in H.
Qed.

(* A clean directory sync only accounts for an already durable state.
   A dirty sync must withdraw before it can enter the full commit path. *)
Definition directory_sync_view (clean authorized : bool) (view : option child_read_stamp) :=
  if clean && authorized then view else None.

Theorem clean_directory_sync_keeps_exact_view current :
  admit_child_read (directory_sync_view true true (Some current)) current false = true.
Proof. apply unrelated_root_barrier_allows_selection. Qed.

Theorem dirty_or_refused_directory_sync_withdraws view :
  directory_sync_view false true view = None /\
  directory_sync_view true false view = None.
Proof. split; reflexivity. Qed.

(* FUSE's explicit file sync first flushes the buffer, then checks the
   durability boundary. Both stages must be clean to retain the read view.
   A subsequent checkpoint still has its own withdrawal boundary. *)
Theorem clean_file_flush_and_sync_keep_view current :
  admit_child_read
    (directory_sync_view true true (directory_sync_view true true (Some current)))
    current false = true.
Proof. apply clean_directory_sync_keeps_exact_view. Qed.

Theorem dirty_or_failed_file_sync_stage_withdraws flush_clean sync_clean flush_ok sync_ok view :
  (flush_clean = false \/ sync_clean = false \/ flush_ok = false \/ sync_ok = false) ->
  directory_sync_view sync_clean sync_ok (directory_sync_view flush_clean flush_ok view) = None.
Proof.
  destruct flush_clean, sync_clean, flush_ok, sync_ok; cbn;
    intuition discriminate.
Qed.

(* The volume batch changes no filesystem binding. Only its append-only
   path keeps a view; the general fallback or a failed attempt withdraws it. *)
Definition volume_read_view (append_only failed : bool) (view : option child_read_stamp) :=
  if append_only && negb failed then view else None.

Theorem volume_append_keeps_view_and_fallback_withdraws view :
  volume_read_view true false view = view /\
  volume_read_view false false view = None /\
  volume_read_view true true view = None.
Proof. repeat split. Qed.

(* A clean export still waits for the real barrier. Read views can survive
   only if this barrier does not repair or publish any Store authority. *)
Definition clean_volume_barrier_view (clean barrier_only failed : bool)
    (view : option child_read_stamp) :=
  volume_read_view (clean && barrier_only) failed view.

Theorem clean_volume_barrier_keeps_view_only_without_authority_work view :
  clean_volume_barrier_view true true false view = view /\
  clean_volume_barrier_view false true false view = None /\
  clean_volume_barrier_view true false false view = None /\
  clean_volume_barrier_view true true true view = None.
Proof. repeat split. Qed.

(* Withdraw before rollback I/O. Previously acquired pins remain in force. *)
Definition volume_rollback (view : option child_read_stamp) (held : bool) :=
  (volume_read_view true true view, held).

Theorem volume_rollback_refuses_new_admission view current held :
  admit_child_read (fst (volume_rollback view held)) current false = false /\
  snd (volume_rollback view held) = held.
Proof. split; reflexivity. Qed.

Definition withdraw_dataset (views : nat -> option child_read_stamp) (writer : nat) :=
  fun reader => scoped_read_after_change reader writer true (views reader).

Theorem withdrawing_one_view_keeps_other_admission views writer sibling current :
  sibling <> writer -> views sibling = Some current ->
  withdraw_dataset views writer writer = None /\
  admit_child_read (withdraw_dataset views writer sibling) current false = true.
Proof.
  intros Different Current. unfold withdraw_dataset. split.
  - apply selected_dataset_write_withdraws_view.
  - rewrite sibling_write_keeps_exact_view by exact Different.
    rewrite Current. apply unrelated_root_barrier_allows_selection.
Qed.

(* A scoped append selects the current EOF and adds its bytes in one step,
   rather than using the caller's offset or an earlier EOF observation. *)
From Stdlib Require Import List.

Definition append_at_eof {A : Type} (file bytes : list A) := (file ++ bytes)%list.

Theorem two_serial_appends_keep_both_payloads {A : Type} (file first second : list A) :
  skipn (length file) (append_at_eof (append_at_eof file first) second) = (first ++ second)%list.
Proof.
  unfold append_at_eof. rewrite <- app_assoc.
  induction file; cbn; auto.
Qed.

(* Typed file ingress withdraws both bindings to the edited inode. Other
   parked views still need to acquire the existing raw-generation pin. *)
Definition withdraw_inode_views dataset inode (views : list (nat * nat)) :=
  filter (fun view => negb (Nat.eqb (fst view) dataset && Nat.eqb (snd view) inode)) views.

Theorem typed_write_withdraws_edited_inode dataset inode views :
  ~ In (dataset, inode) (withdraw_inode_views dataset inode views).
Proof.
  unfold withdraw_inode_views. intro H. apply filter_In in H as [_ H].
  cbn in H. now rewrite !Nat.eqb_refl in H.
Qed.

Theorem typed_write_keeps_other_inode dataset edited reader views :
  edited <> reader -> In (dataset, reader) views ->
  In (dataset, reader) (withdraw_inode_views dataset edited views).
Proof.
  intros Distinct Present. apply filter_In. split; [exact Present |].
  cbn. rewrite Nat.eqb_refl. apply negb_true_iff, Nat.eqb_neq. congruence.
Qed.

(* A successful typed range edit preserves other admissions; an uncertain
   result drops all admissions. Existing pins are not canceled. *)
Definition range_edit_views dataset edited (ok : bool) views :=
  if ok then withdraw_inode_views dataset edited views else nil.

Theorem range_edit_withdraws_edited_but_keeps_untouched dataset edited reader views :
  edited <> reader -> In (dataset, reader) views ->
  ~ In (dataset, edited) (range_edit_views dataset edited true views) /\
  In (dataset, reader) (range_edit_views dataset edited true views).
Proof. intros Distinct Present. split; [apply typed_write_withdraws_edited_inode|
  now apply typed_write_keeps_other_inode]. Qed.

Theorem failed_zero_reservation_keeps_image_without_admissions
    {Image : Type} (image : Image) dataset edited views :
  (image, range_edit_views dataset edited false views) = (image, nil).
Proof. reflexivity. Qed.

(* Sync can fold other inodes' accepted work. A parked view must not come
   from that pending set in the first place; later ingress withdraws it. *)
Definition park_clean_inode pending (view : option child_read_stamp) :=
  if pending : bool then None else view.

Theorem pending_inode_cannot_park pending view current held :
  pending = true -> admit_child_read (park_clean_inode pending view) current held = false.
Proof. now intros ->. Qed.
