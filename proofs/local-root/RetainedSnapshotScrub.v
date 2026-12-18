(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith.

(* The live owner serializes the request with deletion/publication. Scope and
   retention checks resolve the exact source's catalog and retained root before
   the filesystem runs the authenticated transaction and payload verifier. *)
Inductive Report := Failed | Verified (transaction : nat).

Definition scrub (mounted_source exact_source : nat) (retained : option nat)
    (verify : nat -> bool) : Report :=
  if mounted_source =? exact_source then
    match retained with
    | Some root => if verify root then Verified root else Failed
    | None => Failed
    end
  else Failed.

(* The exported claim encloses the same exact filesystem verifier. *)
Definition exported_scrub (exported_claim : bool)
    (opened_source exact_source : nat) (retained : option nat)
    (verify : nat -> bool) : Report :=
  if exported_claim then scrub opened_source exact_source retained verify
  else Failed.

Theorem no_exported_claim_no_verified_snapshot opened exact retained verify :
  exported_scrub false opened exact retained verify = Failed.
Proof. reflexivity. Qed.

Theorem pass_requires_the_exact_retained_root : forall mounted source retained verify root,
  scrub mounted source retained verify = Verified root ->
  mounted = source /\ retained = Some root /\ verify root = true.
Proof.
  intros mounted source [candidate|] verify root H; unfold scrub in H;
    destruct (mounted =? source) eqn:E; try discriminate.
  destruct (verify candidate) eqn:V; try discriminate.
  inversion H; subst. now apply Nat.eqb_eq in E.
Qed.

Theorem exported_pass_requires_claim_and_exact_authenticated_transaction
    held opened exact retained verify root :
  exported_scrub held opened exact retained verify = Verified root ->
  held = true /\ opened = exact /\ retained = Some root /\ verify root = true.
Proof.
  destruct held; cbn [exported_scrub]; [|discriminate].
  intro H. split; [reflexivity|]. now apply pass_requires_the_exact_retained_root in H.
Qed.


Theorem damaged_retained_root_never_falls_back_to_live : forall source old live verify,
  verify old = false -> verify live = true ->
  scrub source source (Some old) verify = Failed.
Proof. intros. unfold scrub. now rewrite Nat.eqb_refl, H. Qed.

Theorem scrub_cannot_change_published_state : forall (state : nat) mounted source retained verify,
  snd (scrub mounted source retained verify, state) = state.
Proof. reflexivity. Qed.

Print Assumptions pass_requires_the_exact_retained_root.
Print Assumptions damaged_retained_root_never_falls_back_to_live.
Print Assumptions scrub_cannot_change_published_state.

Definition verified_snapshot_chain catalog descriptor copies_of_source transaction :=
  catalog && descriptor && copies_of_source && transaction.

Theorem verified_chain_requires_both_typed_roots catalog descriptor source transaction :
  verified_snapshot_chain catalog descriptor source transaction = true ->
  descriptor = true /\ source = true.
Proof. destruct catalog, descriptor, source, transaction; cbn; intuition discriminate. Qed.

(* Property reads authenticate the referenced root, not every copy or payload. *)
Definition filesystem_snapshot_properties catalog descriptor (captured : nat)
    (verify_root : nat -> bool) :=
  if catalog && descriptor && verify_root captured
  then Some captured else None.

Theorem filesystem_properties_require_the_captured_root catalog descriptor captured verify_root reported :
  filesystem_snapshot_properties catalog descriptor captured verify_root = Some reported ->
  reported = captured /\ verify_root captured = true.
Proof.
  unfold filesystem_snapshot_properties.
  destruct catalog, descriptor; cbn; try discriminate.
  destruct (verify_root captured); intro H; [inversion H; auto | discriminate].
Qed.

(* Select fields only after authenticating the captured root and its generation. *)
Definition volume_snapshot_property {A : Type} (bound_generation : nat)
    (verified_generation : option nat) (select : nat -> A) : option A :=
  match verified_generation with
  | Some generation => if generation =? bound_generation then Some (select generation) else None
  | None => None
  end.

Theorem volume_property_requires_the_captured_generation {A : Type}
    bound verified (select : nat -> A) row :
  volume_snapshot_property bound verified select = Some row ->
  verified = Some bound /\ row = select bound.
Proof.
  destruct verified as [generation|]; cbn; try discriminate.
  destruct (generation =? bound) eqn:E; try discriminate.
  apply Nat.eqb_eq in E; subst. intro H; inversion H; auto.
Qed.

(* Report a selected scope independently of the verification result, but
   only return evidence for a completed scan. Catalog refusal has no scope. *)
Inductive SnapshotScope := FilesystemSnapshot | VolumeSnapshot.

Definition exported_scrub_fields (inspection : option (SnapshotScope * Report))
    : option SnapshotScope * option nat :=
  match inspection with
  | None => (None, None)
  | Some (scope, Failed) => (Some scope, None)
  | Some (scope, Verified transaction) => (Some scope, Some transaction)
  end.

Theorem failed_typed_scrub_keeps_scope_without_verified_evidence scope :
  exported_scrub_fields (Some (scope, Failed)) = (Some scope, None).
Proof. reflexivity. Qed.

Theorem refused_snapshot_selection_has_no_scope :
  exported_scrub_fields None = (None, None).
Proof. reflexivity. Qed.

Print Assumptions failed_typed_scrub_keeps_scope_without_verified_evidence.
Print Assumptions refused_snapshot_selection_has_no_scope.

(* Volume verification keeps the captured immutable root pinned even if its
   catalog entry changes. The owner selects and authenticates a bounded
   radix node or leaf at a time; a batch never substitutes the live root.
   The node/leaf walk supplies all references, including distinct payload
   identities in each sparse leaf. Exact receipt/digest checks implement
   [verify]; the theorem does not prove the allocator or decoder. *)
From Coq Require Import List.
Import ListNotations.
Section VolumeWalk.
  Variable reachable : nat -> list nat.
  Variable verify : nat -> nat -> bool.
  Definition complete_volume_scrub (captured : nat) : Report :=
    if forallb (verify captured) (reachable captured)
    then Verified captured else Failed.

  Theorem verified_volume_snapshot_requires_all_captured_objects captured reported :
    complete_volume_scrub captured = Verified reported ->
    reported = captured /\ forall object,
      In object (reachable captured) -> verify captured object = true.
  Proof.
    unfold complete_volume_scrub.
    destruct (forallb (verify captured) (reachable captured)) eqn:H; try discriminate.
    intros E. inversion E; subst. split; auto. exact (proj1 (forallb_forall _ _) H).
  Qed.

  Theorem damaged_retained_object_cannot_report_success captured object :
    In object (reachable captured) -> verify captured object = false ->
    complete_volume_scrub captured = Failed.
  Proof.
    intros Hin Hbad. unfold complete_volume_scrub.
    destruct (forallb (verify captured) (reachable captured)) eqn:H; auto.
    pose proof (proj1 (forallb_forall _ _) H object Hin). congruence.
  Qed.

  (* Reclaim excludes roots still in the pin set even after unlink or rollback. *)
  Definition reclaimable (selected pins : list nat) (root : nat) : bool :=
    negb (existsb (Nat.eqb root) (selected ++ pins)).

  Theorem volume_scrub_pin_excludes_reclaim selected pins captured :
    In captured pins -> reclaimable selected pins captured = false.
  Proof.
    intros Hin. unfold reclaimable.
    assert (existsb (Nat.eqb captured) (selected ++ pins) = true) as H.
    { apply existsb_exists. exists captured. split.
      - apply in_or_app. now right.
      - apply Nat.eqb_refl. }
    now rewrite H.
  Qed.
End VolumeWalk.

Print Assumptions verified_volume_snapshot_requires_all_captured_objects.
Print Assumptions damaged_retained_object_cannot_report_success.
Print Assumptions volume_scrub_pin_excludes_reclaim.

(* Preflight and publication use the same complete walk on the exact
   snapshot, under one exclusive import claim. A report contains the model's
   identity for the captured snapshot. Placement and validation at the second
   walk come from the recovered writer, not the preflight reader. *)
Definition offline_volume_rollback (current : nat) (preflight recovered : Report)
    : nat :=
  match preflight, recovered with
  | Verified admitted, Verified observed =>
      if admitted =? observed then observed else current
  | _, _ => current
  end.

Theorem failed_preflight_preserves_current current recovered :
  offline_volume_rollback current Failed recovered = current.
Proof. reflexivity. Qed.

Theorem failed_recovered_check_preserves_current current preflight :
  offline_volume_rollback current preflight Failed = current.
Proof. now destruct preflight. Qed.

Theorem offline_restore_requires_two_complete_exact_walks
    reachable verify_before verify_after current admitted observed :
  offline_volume_rollback current
    (complete_volume_scrub reachable verify_before admitted)
    (complete_volume_scrub reachable verify_after observed) <> current ->
  admitted = observed /\ forall object, In object (reachable observed) ->
    verify_before observed object = true /\ verify_after observed object = true.
Proof.
  destruct (complete_volume_scrub reachable verify_before admitted) as [|a] eqn:Before;
    [cbn; contradiction|].
  destruct (complete_volume_scrub reachable verify_after observed) as [|b] eqn:After;
    [cbn; contradiction|].
  cbn [offline_volume_rollback]. destruct (a =? b) eqn:Same; [|contradiction].
  apply Nat.eqb_eq in Same.
  apply verified_volume_snapshot_requires_all_captured_objects in Before, After.
  destruct Before as [A CompleteBefore], After as [B CompleteAfter].
  subst. auto.
Qed.

Print Assumptions failed_preflight_preserves_current.
Print Assumptions failed_recovered_check_preserves_current.
Print Assumptions offline_restore_requires_two_complete_exact_walks.

(* A serving owner can yield between reads. Completion is not publication
   authority if either reference, the owner, or the placement changed. *)
Definition live_volume_rollback (current selected_snapshot captured_snapshot start_live : nat)
    (same_owner same_placement admitted : bool) (walk : Report) : nat :=
  match walk with
  | Verified observed =>
      if same_owner && same_placement && admitted &&
         (current =? start_live) && (selected_snapshot =? captured_snapshot) &&
         (observed =? captured_snapshot)
      then observed else current
  | Failed => current
  end.

Theorem failed_live_walk_keeps_current current selected captured start owner placement admit :
  live_volume_rollback current selected captured start owner placement admit Failed = current.
Proof. reflexivity. Qed.

Theorem stale_live_predecessor_cannot_select current selected captured start owner placement admit walk :
  current <> start ->
  live_volume_rollback current selected captured start owner placement admit walk = current.
Proof.
  intro Different. apply Nat.eqb_neq in Different. destruct walk;
    unfold live_volume_rollback; now rewrite ?Different, ?andb_false_r.
Qed.

Theorem live_restore_needs_complete_exact_current_capture reachable verify
    current selected captured start owner placement admit :
  live_volume_rollback current selected captured start owner placement admit
    (complete_volume_scrub reachable verify captured) <> current ->
  owner = true /\ placement = true /\ admit = true /\ current = start /\
  selected = captured /\ forall obj, In obj (reachable captured) -> verify captured obj = true.
Proof.
  intro Changed. destruct (complete_volume_scrub reachable verify captured) as [|observed] eqn:Walk;
    unfold live_volume_rollback in Changed; try contradiction.
  destruct (owner && placement && admit && (current =? start) && (selected =? captured) &&
    (observed =? captured)) eqn:Exact; try contradiction.
  repeat rewrite andb_true_iff in Exact.
  destruct Exact as [[[[[Owner Placement] Admit] Current] Selected] Observed].
  apply Nat.eqb_eq in Current, Selected.
  apply verified_volume_snapshot_requires_all_captured_objects in Walk.
  intuition.
Qed.

Print Assumptions failed_live_walk_keeps_current.
Print Assumptions stale_live_predecessor_cannot_select.
Print Assumptions live_restore_needs_complete_exact_current_capture.

(* A clone shares the retained graph under a new ID. A complete walk
   confers no authority if its source or admitted destination changed. *)
Definition clone_initial_graph (current captured : nat)
    (same_owner same_placement admitted : bool) (walk : Report) : option nat :=
  match walk with
  | Failed => None
  | Verified observed =>
      if same_owner && same_placement && admitted &&
         (current =? captured) && (observed =? captured)
      then Some captured else None
  end.

Theorem clone_requires_complete_exact_admitted_graph reachable verify
    current captured owner placement admit chosen :
  clone_initial_graph current captured owner placement admit
    (complete_volume_scrub reachable verify captured) = Some chosen ->
  owner = true /\ placement = true /\ admit = true /\ current = captured /\
  chosen = captured /\ forall obj, In obj (reachable captured) -> verify captured obj = true.
Proof.
  intro Selected. destruct (complete_volume_scrub reachable verify captured) as [|observed] eqn:Walk;
    unfold clone_initial_graph in Selected; try discriminate.
  destruct (owner && placement && admit && (current =? captured) &&
    (observed =? captured)) eqn:Exact; try discriminate.
  repeat rewrite andb_true_iff in Exact.
  destruct Exact as [[[[Owner Placement] Admit] Current] Observed].
  apply Nat.eqb_eq in Current. injection Selected as Chosen.
  apply verified_volume_snapshot_requires_all_captured_objects in Walk.
  intuition.
Qed.

Theorem failed_clone_walk_selects_nothing current captured owner placement admit :
  clone_initial_graph current captured owner placement admit Failed = None.
Proof. reflexivity. Qed.

Print Assumptions clone_requires_complete_exact_admitted_graph.
Print Assumptions failed_clone_walk_selects_nothing.

(* Erasure reconstruction is an ordinary-read outcome. Scrub additionally
   requires every receipt-named shard to verify before accepting the payload. *)
Definition strict_erasure_scrub all_targets exact_receipt payload_digest :=
  all_targets && exact_receipt && payload_digest.

Theorem reconstructed_payload_does_not_hide_a_damaged_shard exact digest :
  strict_erasure_scrub false exact digest = false.
Proof. reflexivity. Qed.

Theorem erasure_scrub_success_requires_all_evidence targets receipt digest :
  strict_erasure_scrub targets receipt digest = true ->
  targets = true /\ receipt = true /\ digest = true.
Proof. destruct targets, receipt, digest; cbn; intuition discriminate. Qed.

(* The authenticated transaction supplies its envelope and metadata keys. *)
Definition retained_metadata_verified (strict : nat -> bool)
    (envelope metadata : list nat) := forallb strict (envelope ++ metadata).

Theorem retained_scrub_verifies_every_metadata_object strict envelope metadata key :
  retained_metadata_verified strict envelope metadata = true ->
  In key envelope \/ In key metadata -> strict key = true.
Proof.
  unfold retained_metadata_verified. rewrite forallb_forall.
  intros verified present. apply verified, in_or_app, present.
Qed.

(* The presence of both devices is not evidence that both copies of each
   authenticated metadata object are intact. *)
Definition retained_mirror_metadata_verified (left right : nat -> bool)
    (envelope metadata : list nat) :=
  forallb (fun key => left key && right key) (envelope ++ metadata).

Theorem retained_mirror_scrub_requires_both_metadata_copies left right envelope metadata key :
  retained_mirror_metadata_verified left right envelope metadata = true ->
  In key envelope \/ In key metadata -> left key = true /\ right key = true.
Proof.
  unfold retained_mirror_metadata_verified. rewrite forallb_forall.
  intros verified present. apply andb_true_iff, verified, in_or_app, present.
Qed.

(* The current receipt names the required targets. A serving survivor does
   not certify either a missing target or a present but damaged target. *)
Definition replicated_volume_object_verified exact_receipt digest_matches
    (target_verified : nat -> bool) (targets : list nat) :=
  exact_receipt && digest_matches && forallb target_verified targets.

Theorem replicated_volume_scrub_requires_each_receipt_target receipt digest verified targets target :
  replicated_volume_object_verified receipt digest verified targets = true ->
  In target targets -> verified target = true.
Proof.
  unfold replicated_volume_object_verified. rewrite andb_true_iff, forallb_forall.
  intros [_ all_targets] present. now apply all_targets.
Qed.

Theorem retained_replicated_metadata_scrub_requires_each_target
    receipt digest verified targets envelope metadata key target :
  retained_metadata_verified
    (fun key => replicated_volume_object_verified (receipt key) (digest key)
      (verified key) (targets key)) envelope metadata = true ->
  In key envelope \/ In key metadata -> In target (targets key) ->
  verified key target = true.
Proof.
  intros scrub includes required_target.
  pose proof (retained_scrub_verifies_every_metadata_object _ _ _ _ scrub includes) as object.
  exact (replicated_volume_scrub_requires_each_receipt_target _ _ _ _ _ object required_target).
Qed.

(* A retained pack can still be read through an open directory after its
   configured name is replaced. Packed scrub also checks the cold binding. *)
Definition verified_volume_pack_scan uses_pack payloads_verified directory_bound :=
  payloads_verified && (negb uses_pack || directory_bound).

Theorem detached_pack_directory_prevents_positive_scrub payloads_verified :
  verified_volume_pack_scan true payloads_verified false = false.
Proof. destruct payloads_verified; reflexivity. Qed.

Theorem raw_only_scrub_does_not_depend_on_pack_directory payloads_verified directory_bound :
  verified_volume_pack_scan false payloads_verified directory_bound = payloads_verified.
Proof. destruct payloads_verified; reflexivity. Qed.

(* The selected filesystem snapshot table is the authority for retention.
   Bookmarks are omitted; each retained name supplies its authenticated root.
   Two names can retain the same root. Under the exclusive writer, deletion
   selects a new table before nominating objects. A failed or unselected
   publication does not nominate anything. The walker must enumerate the
   exact reachable objects of each retained root or return an error. *)
Section FilesystemRetention.
  Definition snapshot_table := list (nat * nat).
  Variable reachable : nat -> nat -> bool.

  Definition unname (name : nat) (table : snapshot_table) : snapshot_table :=
    filter (fun entry => negb (fst entry =? name)) table.

  Definition retained_objects (current : nat) (table : snapshot_table) object :=
    reachable current object || existsb (fun entry => reachable (snd entry) object) table.

  Definition nominate (selected : bool) (current released name : nat)
      (table : snapshot_table) object :=
    selected && reachable released object &&
      negb (retained_objects current (unname name table) object).

  Theorem unselected_snapshot_deletion_nominates_nothing current released name table object :
    nominate false current released name table object = false.
  Proof. reflexivity. Qed.

  Theorem retained_alias_or_root_protects_object selected current released removed table name root object :
    In (name, root) table -> name <> removed -> reachable root object = true ->
    nominate selected current released removed table object = false.
  Proof.
    intros Present Different Reachable. unfold nominate, retained_objects.
    assert (Exists : existsb (fun entry => reachable (snd entry) object) (unname removed table) = true).
    { apply existsb_exists. exists (name, root). split; [|exact Reachable].
      unfold unname. apply filter_In. split; [exact Present|].
      simpl. apply negb_true_iff, Nat.eqb_neq. exact Different. }
    rewrite Exists, orb_true_r. now destruct (selected && reachable released object).
  Qed.

  Theorem current_root_protects_object selected current released name table object :
    reachable current object = true -> nominate selected current released name table object = false.
  Proof.
    intro Reachable. unfold nominate, retained_objects. rewrite Reachable.
    now destruct (selected && reachable released object).
  Qed.
End FilesystemRetention.

Print Assumptions unselected_snapshot_deletion_nominates_nothing.
Print Assumptions retained_alias_or_root_protects_object.
Print Assumptions current_root_protects_object.

(* The live scrub captures at admission, not when it reads the last payload.
   Pool and local-carrier admission are established by the serving owner;
   [committed] is the exact authenticated typed root it opens at that turn.
   Neither an uncommitted range nor a later publication participates. *)
Definition capture_live_volume (local : bool) (committed : option nat) :=
  if local then committed else None.

Definition finish_live_scrub (capture : option nat) (verify_captured : nat -> bool)
    (current : nat) : Report * nat :=
  (match capture with
   | Some root => if verify_captured root then Verified root else Failed
   | None => Failed
   end, current).

Theorem live_scrub_requires_admitted_committed_root local committed verify current reported :
  fst (finish_live_scrub (capture_live_volume local committed) verify current) = Verified reported ->
  local = true /\ committed = Some reported /\ verify reported = true.
Proof.
  destruct local, committed as [root|]; cbn; try discriminate.
  destruct (verify root) eqn:Checked; try discriminate.
  intro Finished. inversion Finished; subst. auto.
Qed.

Theorem live_scrub_does_not_substitute_or_repair captured current verify :
  verify captured = false ->
  finish_live_scrub (Some captured) verify current = (Failed, current).
Proof. intro Damaged. unfold finish_live_scrub. now rewrite Damaged. Qed.

Print Assumptions live_scrub_requires_admitted_committed_root.
Print Assumptions live_scrub_does_not_substitute_or_repair.

(* The mirror is checked against the digest in the pinned graph, not merely
   against its current receipt. A copy counts only if the receipt identifies
   its member and an exact checked read of that member matches the digest. The
   serving owner rechecks its captured placement epoch on every turn. *)
Definition mirror_object_ok (same_epoch exact_receipt left right : bool) : bool :=
  same_epoch && exact_receipt && left && right.

Theorem mirror_verified_volume_requires_two_exact_targets reachable observe captured reported :
  complete_volume_scrub reachable
    (fun root object => let '(epoch, receipt, copy_a, copy_b) := observe root object in
      mirror_object_ok epoch receipt copy_a copy_b) captured = Verified reported ->
  reported = captured /\ forall object,
    In object (reachable captured) -> observe captured object = (true, true, true, true).
Proof.
  intro VerifiedWalk.
  apply verified_volume_snapshot_requires_all_captured_objects in VerifiedWalk.
  destruct VerifiedWalk as [Same Every]. split; [exact Same|].
  intros object Present. specialize (Every object Present).
  destruct (observe captured object) as [[[epoch receipt] copy_a] copy_b].
  unfold mirror_object_ok in Every.
  repeat rewrite andb_true_iff in Every.
  destruct Every as [[[Hepoch Hreceipt] Ha] Hb].
  now subst.
Qed.

Theorem mirror_survivor_does_not_hide_copy_failure :
  mirror_object_ok true true true false = false /\
  mirror_object_ok true true false true = false.
Proof. split; reflexivity. Qed.

Print Assumptions mirror_verified_volume_requires_two_exact_targets.
Print Assumptions mirror_survivor_does_not_hide_copy_failure.

(* The singleton scrub checks each captured object against both its graph
   digest and exact placement authority. Ordinary reads may recover those
   bytes without the receipt; scrub does not change that policy or write. *)
Definition singleton_object_ok (same_epoch exact_receipt exact_payload : bool) : bool :=
  same_epoch && exact_receipt && exact_payload.

Theorem singleton_verified_volume_requires_receipted_target reachable observe captured reported :
  complete_volume_scrub reachable
    (fun root object => let '(epoch, receipt, payload) := observe root object in
      singleton_object_ok epoch receipt payload) captured = Verified reported ->
  reported = captured /\ forall object,
    In object (reachable captured) -> observe captured object = (true, true, true).
Proof.
  intro VerifiedWalk.
  apply verified_volume_snapshot_requires_all_captured_objects in VerifiedWalk.
  destruct VerifiedWalk as [Same Every]. split; [exact Same|].
  intros object Present. specialize (Every object Present).
  destruct (observe captured object) as [[epoch receipt] payload].
  unfold singleton_object_ok in Every.
  repeat rewrite andb_true_iff in Every.
  destruct Every as [[Epoch Receipt] Payload]. now subst.
Qed.

Theorem singleton_readable_bytes_do_not_hide_missing_receipt :
  singleton_object_ok true false true = false.
Proof. reflexivity. Qed.

Print Assumptions singleton_verified_volume_requires_receipted_target.
Print Assumptions singleton_readable_bytes_do_not_hide_missing_receipt.

(* A degraded two-member mirror can serve a readable snapshot, but cannot
   report the copy that was not observed as verified. *)
Definition scrub_filesystem_on_roster (two_member_mirror missing : bool)
    mounted source retained verify : Report :=
  if two_member_mirror && missing then Failed
  else scrub mounted source retained verify.

Theorem no_verified_filesystem_snapshot_on_one_member_of_two
    mounted source retained verify :
  scrub_filesystem_on_roster true true mounted source retained verify = Failed.
Proof. reflexivity. Qed.

Theorem complete_roster_does_not_change_the_selected_transaction
    mirror mounted source retained verify :
  scrub_filesystem_on_roster mirror false mounted source retained verify =
  scrub mounted source retained verify.
Proof. now destruct mirror. Qed.

(* Visibility is checked before invoking the filesystem verifier. A hidden
   mount cannot supply a report, even when its retained transaction is valid. *)
Definition live_filesystem_scrub (visible : bool) mounted source retained verify : option Report :=
  if visible then Some (scrub mounted source retained verify) else None.

Theorem live_filesystem_scrub_requires_visible_exact_source
    visible mounted source retained verify root :
  live_filesystem_scrub visible mounted source retained verify = Some (Verified root) ->
  visible = true /\ mounted = source /\ retained = Some root /\ verify root = true.
Proof.
  destruct visible; cbn [live_filesystem_scrub]; [|discriminate].
  intros VerifiedReport. injection VerifiedReport as Checked.
  split; [reflexivity|]. now apply pass_requires_the_exact_retained_root in Checked.
Qed.

Print Assumptions live_filesystem_scrub_requires_visible_exact_source.

(* Administrative retirement is an optional turn, not restore authority. It
   can run only after accepting the unchanged, completely checked capture.
   The same capture must still pass against the post-turn state. *)
Definition exact_rollback_capture (live retained start captured : nat)
    (owner placement admitted : bool) (walk : Report) : bool :=
  match walk with
  | Failed => false
  | Verified observed => owner && placement && admitted &&
      (live =? start) && (retained =? captured) && (observed =? captured)
  end.

Definition retires_before_live_rollback (complete_due_mirror quiescent : bool)
    live retained start captured owner placement admitted walk : bool :=
  complete_due_mirror && quiescent &&
  exact_rollback_capture live retained start captured owner placement admitted walk.

Theorem unverified_rollback_cannot_retire mirror quiet live retained start captured owner placement admitted :
  retires_before_live_rollback mirror quiet live retained start captured owner placement admitted Failed = false.
Proof. unfold retires_before_live_rollback, exact_rollback_capture. apply andb_false_r. Qed.

Theorem retirement_needs_quiescence_and_exact_roots mirror quiet live retained start captured owner placement admitted walk :
  retires_before_live_rollback mirror quiet live retained start captured owner placement admitted walk = true ->
  mirror = true /\ quiet = true /\ live = start /\ retained = captured /\
  owner = true /\ placement = true /\ admitted = true /\ walk = Verified captured.
Proof.
  destruct walk as [|observed]; unfold retires_before_live_rollback, exact_rollback_capture.
  - rewrite andb_false_r. discriminate.
  - repeat rewrite andb_true_iff.
    intros [[Mirror Quiet] [[[[[Owner Placement] Admitted] Live] Retained] Walk]].
    apply Nat.eqb_eq in Live, Retained, Walk. now subst.
Qed.

Definition select_after_rollback_retirement live retained start captured owner placement admitted walk
    (settled : bool) : nat :=
  if settled then live_volume_rollback live retained captured start owner placement admitted walk else live.

Theorem rollback_retirement_is_not_a_selection live retained start captured owner placement admitted walk settled :
  (settled = false \/ live <> start \/ retained <> captured \/ placement = false) ->
  select_after_rollback_retirement live retained start captured owner placement admitted walk settled = live.
Proof.
  intros [Unsettled | [StaleLive | [StaleRetained | Placement]]].
  - now subst.
  - destruct settled; [apply stale_live_predecessor_cannot_select; exact StaleLive | reflexivity].
  - apply Nat.eqb_neq in StaleRetained. destruct settled, walk; cbn [select_after_rollback_retirement live_volume_rollback];
      now rewrite ?StaleRetained, ?andb_false_r.
  - subst. destruct settled, walk; cbn [select_after_rollback_retirement live_volume_rollback];
      now rewrite ?andb_false_r, ?andb_false_l.
Qed.

Print Assumptions unverified_rollback_cannot_retire.
Print Assumptions retirement_needs_quiescence_and_exact_roots.
Print Assumptions rollback_retirement_is_not_a_selection.

(* Creating a clone may take the bounded mirror history turn only after
   the same exact, complete check used by publication. The turn itself
   installs no clone; publication must pass that check again. *)
Definition clone_creation_may_retire mirror quiet current captured owner placement admit walk :=
  match clone_initial_graph current captured owner placement admit walk with
  | Some _ => mirror && quiet
  | None => false
  end.

Theorem unverified_clone_cannot_retire mirror quiet current captured owner placement admit :
  clone_creation_may_retire mirror quiet current captured owner placement admit Failed = false.
Proof. reflexivity. Qed.

Theorem clone_history_turn_requires_exact_graph mirror quiet reachable verify
    current captured owner placement admit :
  clone_creation_may_retire mirror quiet current captured owner placement admit
    (complete_volume_scrub reachable verify captured) = true ->
  mirror = true /\ quiet = true /\ owner = true /\ placement = true /\ admit = true /\
  current = captured /\ forall obj, In obj (reachable captured) -> verify captured obj = true.
Proof.
  unfold clone_creation_may_retire.
  destruct (clone_initial_graph current captured owner placement admit
    (complete_volume_scrub reachable verify captured)) as [chosen |] eqn:Exact; try discriminate.
  apply clone_requires_complete_exact_admitted_graph in Exact.
  rewrite andb_true_iff. intuition.
Qed.

(* Deletion uses an admitted release plan and must match both typed
   identities after an optional history turn. A turn is not a deletion. *)
Definition clone_delete_after_turn settled publishable release_ok
    (clone source admitted_clone admitted_source : nat) : bool :=
  settled && publishable && release_ok && (clone =? admitted_clone) && (source =? admitted_source).

Theorem clone_history_turn_cannot_delete_changed_lineage settled publishable release_ok
    clone source admitted_clone admitted_source :
  clone_delete_after_turn settled publishable release_ok clone source admitted_clone admitted_source = true ->
  settled = true /\ publishable = true /\ release_ok = true /\
  clone = admitted_clone /\ source = admitted_source.
Proof.
  unfold clone_delete_after_turn. repeat rewrite andb_true_iff.
  intros [[[[Settled Publishable] Release] Clone] Source].
  apply Nat.eqb_eq in Clone, Source. intuition.
Qed.

Print Assumptions unverified_clone_cannot_retire.
Print Assumptions clone_history_turn_requires_exact_graph.
Print Assumptions clone_history_turn_cannot_delete_changed_lineage.
