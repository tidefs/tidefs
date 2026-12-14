(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List PeanoNat.

(* One admitted volume seed and its local journal, held exclusively. [key]
   names the domain, slot and freshly generated journal identity. Publication
   of a complete journal and selection of the bound Pool root are separate
   durable cuts. Partial staging is not a named journal. *)
Record journal := Journal { key : nat; pristine : bool }.

Definition may_create_journal (binding : option nat) (log : option journal) :=
  match binding, log with None, None => true | _, _ => false end.

Definition may_bind (exact_seed : bool) (binding : option nat) (log : option journal) :=
  match binding, log with
  | None, Some j => exact_seed && pristine j
  | _, _ => false
  end.

Definition ready_pair (binding : option nat) (log : option journal) :=
  match binding, log with
  | Some sealed, Some j => sealed =? key j
  | _, _ => false
  end.

Definition may_serve binding log (verified_prefix : bool) :=
  ready_pair binding log && verified_prefix.

Definition may_bootstrap (explicit : bool) (slot : nat) binding log :=
  match log with
  | Some j => explicit && (slot =? 1) && ready_pair binding log && pristine j
  | None => false
  end.

Theorem bound_volume_cannot_replace_missing_journal sealed :
  may_create_journal (Some sealed) None = false.
Proof. reflexivity. Qed.

Theorem unbound_volume_refuses_used_journal exact_seed j :
  pristine j = false -> may_bind exact_seed None (Some j) = false.
Proof. intros H. simpl. rewrite H. apply andb_false_r. Qed.

Theorem enrolled_volume_serve_needs_exact_journal_and_prefix binding log prefix :
  may_serve binding log prefix = true ->
  exists j, binding = Some (key j) /\ log = Some j /\ prefix = true.
Proof.
  destruct binding as [sealed|], log as [j|]; simpl; try discriminate.
  intros H. apply andb_true_iff in H as [same ->].
  apply Nat.eqb_eq in same. subst sealed. now exists j.
Qed.

Theorem cuts_resume_without_replacing_journal slot n :
  let j := Journal n true in
  may_create_journal None None = true /\
  may_bind true None (Some j) = true /\
  may_create_journal (Some n) (Some j) = false /\
  may_bootstrap true slot (Some n) (Some j) = (slot =? 1).
Proof. simpl. rewrite Nat.eqb_refl. now rewrite !andb_true_r. Qed.

Theorem bootstrap_does_not_repeat slot binding j :
  pristine j = false -> may_bootstrap true slot binding (Some j) = false.
Proof. intros H. unfold may_bootstrap. rewrite H. apply andb_false_r. Qed.

(* Configuration supplies expected identities, not enrollment evidence.
   A check does not take a device or journal, and a checked deployment is not
   permission to start with a different seed or with mismatched custody. *)
Inductive request := Check | Create | Reopen.
Definition may_open_member (op:request) (deployment_ok:bool) :=
  match op with Check => false | _ => deployment_ok end.
Definition deployment_allows_start op deployment_ok geometry_ok binding log prefix :=
  may_open_member op deployment_ok && geometry_ok && may_serve binding log prefix.

Theorem deployment_check_never_opens_member deployment_ok :
  may_open_member Check deployment_ok = false.
Proof. reflexivity. Qed.

Theorem deployment_does_not_override_journal_or_geometry op valid geometry binding log prefix :
  deployment_allows_start op valid geometry binding log prefix = true ->
  geometry = true /\ exists j, binding = Some (key j) /\ log = Some j /\ prefix = true.
Proof.
  unfold deployment_allows_start. rewrite !andb_true_iff.
  intros [[_ H] S]. split; auto using enrolled_volume_serve_needs_exact_journal_and_prefix.
Qed.

(* Credential staging is private. The named bundle becomes visible only after
   the complete files and directory are synced; publishing never replaces a
   named bundle. Issuance does not touch the runtime roster seal. *)
Definition credential_publish (staged : option nat) (staged_synced : bool)
    (named : option nat) :=
  match named with
  | Some _ => named
  | None => if staged_synced then staged else None
  end.

Theorem partial_credential_is_never_named staged :
  credential_publish staged false None = None.
Proof. reflexivity. Qed.

Theorem named_credential_is_never_replaced staged synced old :
  credential_publish staged synced (Some old) = Some old.
Proof. reflexivity. Qed.

(* The caller can identify a newly published bundle on output failure only
   after the parent sync succeeds. Receipt delivery is not enrollment. *)
Definition credential_lost_receipt (named : option nat)
    (parent_synced delivered : bool) :=
  if parent_synced && negb delivered then named else None.

Theorem credential_lost_receipt_requires_synced_name named synced delivered id :
  credential_lost_receipt named synced delivered = Some id ->
  named = Some id /\ synced = true /\ delivered = false.
Proof. now destruct synced, delivered. Qed.

Print Assumptions credential_lost_receipt_requires_synced_name.

(* Node identity creation syncs two files, not a bundle directory. The
   receipt contains only the node ID and paths, not the credential bytes. *)
Definition node_identity_receipt (id private_path public_path : nat)
    (private_synced public_synced delivered : bool) :=
  if private_synced && public_synced then
    (delivered, if delivered then None else Some (id, private_path, public_path))
  else (false, None).

Theorem node_identity_lost_receipt_keeps_both_paths id private_path public_path :
  node_identity_receipt id private_path public_path true true false =
  (false, Some (id, private_path, public_path)).
Proof. reflexivity. Qed.

Theorem node_identity_receipt_requires_both_files_synced id private_path public_path private_synced public_synced delivered :
  node_identity_receipt id private_path public_path private_synced public_synced delivered <>
    (false, None) -> private_synced = true /\ public_synced = true.
Proof. destruct private_synced, public_synced; simpl; intuition discriminate. Qed.

Print Assumptions node_identity_lost_receipt_keeps_both_paths.
Print Assumptions node_identity_receipt_requires_both_files_synced.

Definition allowed_leaf (request_proves_key explicit_role signer_matches : bool) :=
  request_proves_key && explicit_role && signer_matches.

Theorem leaf_needs_explicit_signing_authority request role signer :
  allowed_leaf request role signer = true ->
  request = true /\ role = true /\ signer = true.
Proof. unfold allowed_leaf. now rewrite !andb_true_iff; intuition. Qed.

Definition accepts_enrolled_leaf (sealed leaf : nat) := sealed =? leaf.

Theorem signed_leaf_cannot_replace_sealed_identity sealed leaf request role signer :
  allowed_leaf request role signer = true ->
  sealed <> leaf -> accepts_enrolled_leaf sealed leaf = false.
Proof. unfold accepts_enrolled_leaf. intros _. apply Nat.eqb_neq. Qed.

(* Exact typed roster identity models a collision-free comparison of the
   encoded pins, incarnations and roles. Lists here mean canonical slot and
   holder order. Routes are deliberately not part of this authority. *)
Record block_admission := BlockAdmission {
  vote_pins : list (nat * nat);
  service_pins : list (nat * nat);
  holder_rows : list (nat * nat * bool * nat)
}.
Record routed_block := RoutedBlock { admitted : block_admission; routes : list nat }.
Definition same_block_epoch (durable : block_admission) (local : routed_block) :=
  durable = admitted local.
Definition block_holder_allowed durable local row quorum :=
  same_block_epoch durable local /\ List.In row (holder_rows (admitted local)) /\ quorum = true.

Theorem block_holder_admission_requires_sealed_role durable local who inc write pin quorum :
  block_holder_allowed durable local (who, inc, write, pin) quorum ->
  List.In (who, inc, write, pin) (holder_rows durable) /\ quorum = true.
Proof. intros (E & I & Q). unfold same_block_epoch in E. now rewrite E. Qed.

Theorem changed_service_pin_cannot_match_sealed_block durable local :
  service_pins durable <> service_pins (admitted local) ->
  ~ same_block_epoch durable local.
Proof. unfold same_block_epoch. intros N E. now rewrite E in N. Qed.

Theorem block_route_change_preserves_admission durable pins before after row q :
  block_holder_allowed durable (RoutedBlock pins before) row q <->
  block_holder_allowed durable (RoutedBlock pins after) row q.
Proof. reflexivity. Qed.

Theorem conflicting_block_holder_rosters_cannot_share_vote_domain a b :
  holder_rows (admitted a) <> holder_rows (admitted b) ->
  forall durable, same_block_epoch durable a -> ~ same_block_epoch durable b.
Proof. unfold same_block_epoch. intros N d A B. rewrite <- A, <- B in N. auto. Qed.

(* Startup holds the local Pool claim while comparing the read-only member
   binding with the locked journal. Even label activation requires that gate. *)
Definition may_activate_member (exact_roster : bool) (binding : option nat)
    (log : journal) (create : bool) :=
  exact_roster &&
  match binding with
  | Some sealed => (sealed =? key log) && (negb create || pristine log)
  | None => create && pristine log
  end.

Theorem wrong_roster_cannot_activate_member binding log create :
  may_activate_member false binding log create = false.
Proof. reflexivity. Qed.

Theorem foreign_journal_cannot_activate_member roster sealed log create :
  sealed <> key log -> may_activate_member roster (Some sealed) log create = false.
Proof.
  intros Different. apply Nat.eqb_neq in Different.
  unfold may_activate_member. rewrite Different. apply andb_false_r.
Qed.

(* Offline rebuild uses the surviving locked journal and its independently
   retained ID. The replacement is either the exact seed or already bound
   to this same journal after an interrupted replay. *)
Definition rebuild_binding (matches_slot_and_roster exact_seed : bool)
    (expected : nat) (committed_end : option nat) (log : option journal)
    (binding : option nat) :=
  match committed_end, log with
  | Some _, Some j =>
      if matches_slot_and_roster && (expected =? key j) &&
        (match binding with Some n => n =? key j | None => exact_seed end)
      then Some (key j) else None
  | _, _ => None
  end.

Theorem rebuild_needs_surviving_committed_journal slot seed expected committed log binding id :
  rebuild_binding slot seed expected committed log binding = Some id ->
  exists end_index j, committed = Some end_index /\ log = Some j /\
    id = key j /\ slot = true /\ expected = id.
Proof.
  destruct committed as [end_index|], log as [j|]; try discriminate.
  simpl. destruct slot; try discriminate. simpl.
  destruct (expected =? key j) eqn:E; try discriminate. simpl.
  destruct (match binding with Some n => n =? key j | None => seed end);
    try discriminate.
  intro H. inversion H. apply Nat.eqb_eq in E. now exists end_index, j.
Qed.

Theorem interrupted_rebuild_retries_with_same_binding slot seed expected committed log before id :
  rebuild_binding slot seed expected committed log before = Some id ->
  rebuild_binding slot false expected committed log (Some id) = Some id.
Proof.
  intro H. apply rebuild_needs_surviving_committed_journal in H as (n & j & -> & -> & -> & -> & ->).
  simpl. now rewrite Nat.eqb_refl.
Qed.

(* Rebuild selects the durable committed endpoint, not the last stored row. *)
Theorem rebuild_never_replays_uncommitted_suffix (committed suffix : list nat) :
  firstn (length committed) (committed ++ suffix) = committed.
Proof. rewrite firstn_app, firstn_all, Nat.sub_diag. simpl. now rewrite app_nil_r. Qed.

(* The journal seal for slot 4 includes the consensus leaf as well as the
   genesis seal. A holder-service key is not part of offline authorization. *)
Definition rebuild_promoted genesis leaf saved_genesis saved_leaf seed expected committed log binding :=
  rebuild_binding ((genesis =? saved_genesis) && (leaf =? saved_leaf))
    seed expected committed log binding.

Theorem promoted_rebuild_requires_its_consensus_leaf genesis leaf saved_genesis saved_leaf
    seed expected committed log binding outcome :
  rebuild_promoted genesis leaf saved_genesis saved_leaf seed expected committed log binding = Some outcome ->
  genesis = saved_genesis /\ leaf = saved_leaf /\ outcome = expected.
Proof.
  unfold rebuild_promoted. intro H.
  apply rebuild_needs_surviving_committed_journal in H as (n & j & _ & _ & Outcome & Matches & Id).
  apply andb_true_iff in Matches as [Genesis Leaf].
  repeat split.
  - now apply Nat.eqb_eq.
  - now apply Nat.eqb_eq.
  - now rewrite Outcome, Id.
Qed.

(* The offline path authenticates the original custody at the journal, not
   a live endpoint. The original leaf must still validate as historical
   identity and the local key must match. A build receipt starts no voter. *)
Definition offline_member_rebuild historical keys matches seed expected committed log binding :=
  if historical && keys then rebuild_binding matches seed expected committed log binding
  else None.
Definition rebuilt_can_serve (receipt : option nat) (current : bool) :=
  match receipt with Some _ => current | None => false end.

Theorem offline_rebuild_requires_original_custody historical keys matches seed expected committed log binding id :
  offline_member_rebuild historical keys matches seed expected committed log binding = Some id ->
  historical = true /\ keys = true /\
  exists n j, committed = Some n /\ log = Some j /\ id = key j /\ matches = true /\ expected = id.
Proof.
  unfold offline_member_rebuild. destruct (historical && keys) eqn:E; [|discriminate].
  apply andb_true_iff in E as [H K]. intros R. repeat split; auto.
  now apply rebuild_needs_surviving_committed_journal in R.
Qed.

Theorem offline_rebuild_does_not_restore_live_authority receipt : rebuilt_can_serve receipt false = false.
Proof. now destruct receipt. Qed.

(* Reporting follows both replay and release of the local member claim.
   A failed delivery retains the local completion but supplies no authority. *)
Inductive rebuild_report := RebuildUnconfirmed | RebuildReported (position : nat)
  | RebuildReportLost (position : nat).
Definition report_rebuild (local : option nat) (released delivered : bool) :=
  match local, released, delivered with
  | Some position, true, true => RebuildReported position
  | Some position, true, false => RebuildReportLost position
  | _, _, _ => RebuildUnconfirmed
  end.

Theorem rebuild_lost_report_requires_completed_local_replay local released delivered position :
  report_rebuild local released delivered = RebuildReportLost position ->
  local = Some position /\ released = true /\ delivered = false /\
  rebuilt_can_serve local false = false.
Proof. destruct local, released, delivered; simpl; try discriminate.
 intros [= <-]. auto. Qed.

Print Assumptions rebuild_lost_report_requires_completed_local_replay.

(* Both writer carriers consume a projection of the validated deployment.
   Local arguments select one writer and supply its matching key; they do not
   supply a second domain or roster. Preparing a client is not a grant. *)
Record writer_deployment := WriterDeployment {
  writer_domain : nat;
  writer_services : list nat;
  writer_rows : nat -> option (nat * bool)
}.
Definition writer_projection d id local_key : option (nat * list nat * nat) :=
  match writer_rows d id with
  | Some (pin, true) =>
      if pin =? local_key then Some (writer_domain d, writer_services d, id) else None
  | _ => None
  end.

Theorem writer_projection_needs_exact_writer d id local_key domain services holder :
  writer_projection d id local_key = Some (domain, services, holder) ->
  writer_rows d id = Some (local_key, true) /\
  domain = writer_domain d /\ services = writer_services d /\ holder = id.
Proof.
  unfold writer_projection. destruct (writer_rows d id) as [[p []]|]; try discriminate.
  destruct (p =? local_key) eqn:E; try discriminate.
  apply Nat.eqb_eq in E. subst p. intros H. inversion H. auto.
Qed.

Definition writer_may_serve (projection : option (nat * list nat * nat)) committed_grant :=
  match projection with Some _ => committed_grant | _ => false end.

Theorem writer_projection_is_not_a_grant d id local_key :
  writer_may_serve (writer_projection d id local_key) false = false.
Proof. unfold writer_may_serve. now destruct (writer_projection d id local_key). Qed.

(* The applied reservation table is read only after a leader read barrier.
   A successful empty set is distinct from failure to confirm the quorum. *)
Record reservation_view := ReservationView {
  applied_position : nat;
  active_grants : list nat
}.

Definition volume_status (exact_writer exact_operator : bool) (expected sealed : nat)
    (barrier : option nat) (view : reservation_view) : option reservation_view :=
  match barrier with
  | None => None
  | Some minimum =>
      if (exact_writer || exact_operator) && (expected =? sealed) && (minimum <=? applied_position view)
      then Some view else None
  end.

Theorem volume_status_requires_current_quorum writer operator expected sealed barrier view answer :
  volume_status writer operator expected sealed barrier view = Some answer ->
  (writer = true \/ operator = true) /\ expected = sealed /\
  exists minimum, barrier = Some minimum /\ minimum <= applied_position answer /\ answer = view.
Proof.
  unfold volume_status. destruct barrier as [minimum|]; [|discriminate].
  destruct (_ && _ && _) eqn:C; [|discriminate]. intros H; inversion H; subst view.
  apply andb_true_iff in C as [C Hpos]. apply andb_true_iff in C as [Hrole Hseal].
  apply orb_true_iff in Hrole.
  apply Nat.eqb_eq in Hseal. apply Nat.leb_le in Hpos.
  split; [exact Hrole|]. split; [exact Hseal|].
  exists minimum. split; [reflexivity|]. split; [exact Hpos|reflexivity].
Qed.

Theorem volume_status_unknown_is_not_empty writer operator expected sealed position :
  volume_status writer operator expected sealed None (ReservationView position nil) = None.
Proof. reflexivity. Qed.

Definition inspect_only writer operator expected sealed barrier view :=
  (volume_status writer operator expected sealed barrier view, view).

Theorem volume_status_never_releases_grants writer operator expected sealed barrier view :
  snd (inspect_only writer operator expected sealed barrier view) = view.
Proof. reflexivity. Qed.

(* Delivery of a status report cannot change the reservation table or
   turn a missing quorum observation into a successful empty report. *)
Definition status_exit (report : option reservation_view) (delivered : bool) :=
  if delivered then match report with Some _ => 0 | None => 2 end else 1.

Theorem status_success_requires_confirmed_delivery writer operator expected sealed barrier view delivered :
  let '(report, unchanged) := inspect_only writer operator expected sealed barrier view in
  unchanged = view /\
  (status_exit report delivered = 0 ->
   delivered = true /\ exists minimum, barrier = Some minimum /\ minimum <= applied_position view).
Proof.
  unfold inspect_only. split; [reflexivity|].
  destruct delivered; [|discriminate].
  destruct (volume_status writer operator expected sealed barrier view) eqn:S; [|discriminate].
  intros _. split; [reflexivity|].
  apply volume_status_requires_current_quorum in S as (_ & _ & minimum & B & P & ->).
  now exists minimum.
Qed.

Print Assumptions status_success_requires_confirmed_delivery.

(* Resume never writes payload. It either publishes missing labels in order
   or confirms the complete seed without any new label publication. *)
Record seed_install := SeedInstall {
  blank : bool;
  verified_payload : bool;
  backup_label : bool;
  primary_label : bool
}.

Inductive install_step (source_verified exclusive exact_disjoint resume : bool)
    (primary_zero durable payload_exact backup_exact primary_exact : bool) : seed_install -> seed_install -> Prop :=
| WritePayload : source_verified = true -> exclusive = true -> exact_disjoint = true ->
    resume = false ->
    install_step source_verified exclusive exact_disjoint resume primary_zero durable payload_exact backup_exact primary_exact
      (SeedInstall true false false false) (SeedInstall false false false false)
| ReadBack : forall backup,
    source_verified = true -> exclusive = true -> exact_disjoint = true ->
    primary_zero = true -> durable = true -> payload_exact = true ->
    (backup = true -> resume = true /\ backup_exact = true) ->
    install_step source_verified exclusive exact_disjoint resume primary_zero durable payload_exact backup_exact primary_exact
      (SeedInstall false false backup false) (SeedInstall false true backup false)
| ConfirmComplete :
    resume = true -> source_verified = true -> exclusive = true -> exact_disjoint = true ->
    durable = true -> payload_exact = true -> backup_exact = true -> primary_exact = true ->
    install_step source_verified exclusive exact_disjoint resume primary_zero durable payload_exact backup_exact primary_exact
      (SeedInstall false false true true) (SeedInstall false true true true)
| PublishBackup :
    install_step source_verified exclusive exact_disjoint resume primary_zero durable payload_exact backup_exact primary_exact
      (SeedInstall false true false false) (SeedInstall false true true false)
| PublishPrimary :
    install_step source_verified exclusive exact_disjoint resume primary_zero durable payload_exact backup_exact primary_exact
      (SeedInstall false true true false) (SeedInstall false true true true).

Theorem seed_install_write_needs_verified_blank_target s e d r z u x y q a b :
  install_step s e d r z u x y q a b -> blank a = true -> s = true /\ e = true /\ d = true.
Proof. intros H. inversion H; simpl; intuition discriminate. Qed.

Theorem seed_install_selected_label_implies_exact_payload s e d r z u x y q a b :
  install_step s e d r z u x y q a b -> primary_label b = true -> verified_payload b = true.
Proof. intros H. now inversion H. Qed.

Theorem seed_install_resume_never_writes_payload s e d z u x y q a b :
  install_step s e d true z u x y q a b -> blank a = false.
Proof. intro H. inversion H; subst; simpl in *; intuition discriminate. Qed.

Theorem seed_install_readback_needs_verified_durable_exact_payload s e d r z u x y q backup :
  install_step s e d r z u x y q
    (SeedInstall false false backup false) (SeedInstall false true backup false) ->
  s = true /\ e = true /\ d = true /\ z = true /\ u = true /\ x = true /\
  (backup = true -> r = true /\ y = true).
Proof. intros H. inversion H; subst; intuition discriminate. Qed.

Theorem seed_install_existing_backup_is_not_rewritten s e d r z u x y q a b :
  install_step s e d r z u x y q a b -> backup_label a = true ->
  b = SeedInstall false true true false \/ b = SeedInstall false true true true.
Proof. intros H. inversion H; subst; simpl; intros E; try discriminate.
- left. now subst backup.
- now right.
- now right.
Qed.

Theorem seed_install_confirm_complete_needs_exact_seed s e d r z u x y q b :
  install_step s e d r z u x y q (SeedInstall false false true true) b ->
  b = SeedInstall false true true true /\
  r = true /\ s = true /\ e = true /\ d = true /\ u = true /\ x = true /\ y = true /\ q = true.
Proof. intro H. inversion H; subst; repeat split; reflexivity. Qed.

(* Losing the report after installation does not undo the selected labels.
   Exact --resume still has to verify the whole completed target. *)
Definition seed_install_report (installed : seed_install) (delivered : bool) :=
  (installed, primary_label installed && verified_payload installed && delivered).

Theorem seed_install_lost_report_preserves_complete_target s e d r z u x y q a b :
  install_step s e d r z u x y q a b -> primary_label b = true ->
  seed_install_report b false = (b, false) /\ verified_payload b = true.
Proof. intros H P. split.
- unfold seed_install_report. now destruct (primary_label b), (verified_payload b).
- eapply seed_install_selected_label_implies_exact_payload; eauto.
Qed.

Print Assumptions seed_install_lost_report_preserves_complete_target.

(* The public bundle stages the report and exact copied pins off-path.
   Validation sees the same relative files that the operator will distribute.
   Only the final no-replace operation can publish a bundle. *)
Record deployment_bundle := DeploymentBundle {
  deployment_root : nat;
  deployment_pins : list nat
}.

Definition publish_deployment (existing : option deployment_bundle)
    (report_root : nat) (copied_pins : list nat) (validated : bool) :=
  match existing, validated with
  | None, true => Some (DeploymentBundle report_root copied_pins)
  | _, _ => existing
  end.

Theorem deployment_generation_preserves_named_bundle old root pins checked :
  publish_deployment (Some old) root pins checked = Some old.
Proof. now destruct checked. Qed.

Theorem deployment_generation_publishes_only_validated_inputs root pins checked bundle :
  publish_deployment None root pins checked = Some bundle ->
  checked = true /\ deployment_root bundle = root /\ deployment_pins bundle = pins.
Proof. destruct checked; [intros H; now inversion H|discriminate]. Qed.

(* The path is reported only after publication and parent sync. Delivery
   failure changes the report, not the bundle that was already named. *)
Inductive deployment_receipt := NotConfirmed | Reported | OutputFailed.
Definition report_deployment (named : option deployment_bundle) (synced delivered : bool) :=
  match named, synced, delivered with
  | Some _, true, true => Reported
  | Some _, true, false => OutputFailed
  | _, _, _ => NotConfirmed
  end.

Theorem deployment_output_failure_keeps_valid_bundle root pins checked synced :
  report_deployment (publish_deployment None root pins checked) synced false = OutputFailed ->
  checked = true /\ synced = true /\
  publish_deployment None root pins checked = Some (DeploymentBundle root pins).
Proof. destruct checked, synced; simpl; try discriminate; auto. Qed.

Print Assumptions deployment_output_failure_keeps_valid_bundle.

(* The reader and its source must be distinct read rows of the one validated
   deployment. A private endpoint selects a route, not a domain, voter set,
   source incarnation, or quorum grant. Here a row carries its pin and incarnation. *)
Definition reader_projection (read_row : nat -> option (nat * nat))
    (domain : nat) (services : list nat) reader source key :=
  match read_row reader, read_row source with
  | Some (pin, _), Some (_, epoch) =>
      if (pin =? key) && negb (reader =? source)
      then Some (domain, services, epoch) else None
  | _, _ => None
  end.

Theorem reader_projection_uses_exact_read_rows rows domain services reader source key result route epoch :
  reader_projection rows domain services reader source key = Some (result, route, epoch) ->
  result = domain /\ route = services /\ reader <> source /\
  exists own_epoch source_pin,
    rows reader = Some (key, own_epoch) /\ rows source = Some (source_pin, epoch).
Proof.
  unfold reader_projection.
  destruct (rows reader) as [[p re]|]; [|discriminate].
  destruct (rows source) as [[sp se]|]; [|discriminate].
  destruct ((p =? key) && negb (reader =? source)) eqn:C; [|discriminate].
  intros H; inversion H; subst. apply andb_true_iff in C as [P D].
  apply Nat.eqb_eq in P; subst p. apply negb_true_iff in D. apply Nat.eqb_neq in D.
  repeat split; try assumption. now exists re, sp.
Qed.

Theorem reader_projection_needs_a_committed_grant rows domain services reader source key :
  writer_may_serve (reader_projection rows domain services reader source key) false = false.
Proof. unfold writer_may_serve. now destruct (reader_projection rows domain services reader source key). Qed.

(* The colocated source and voter share a single validated deployment.
   A valid private route selects rows, but never supplies another root or
   service roster and never authorizes a transfer by itself. *)
Definition source_preflight rows domain services source sink key (route_valid : bool) :=
  if route_valid then reader_projection rows domain services source sink key
  else None.

Theorem source_preflight_uses_voter_inputs rows domain services source sink key valid d r epoch :
  source_preflight rows domain services source sink key valid = Some (d, r, epoch) ->
  valid = true /\ d = domain /\ r = services /\ source <> sink /\
  exists source_epoch sink_pin,
    rows source = Some (key, source_epoch) /\ rows sink = Some (sink_pin, epoch).
Proof.
  destruct valid; [|discriminate]. simpl. intro H. split; [reflexivity|].
  now apply reader_projection_uses_exact_read_rows in H.
Qed.

Theorem source_preflight_needs_a_committed_grant rows domain services source sink key valid :
  writer_may_serve (source_preflight rows domain services source sink key valid) false = false.
Proof. destruct valid; [apply reader_projection_needs_a_committed_grant|reflexivity]. Qed.

(* A deployment has one set of exact holder pins, including expired sealed
   rows. The historical check confirms chain and client purpose for recovery;
   it is never a substitute for current authentication. A new deployment
   cannot use the historical branch. *)
Inductive holder_check := Current | Expired | Invalid.

Definition retain_holder (new_deployment : bool) check (verified_at_expiry : bool)
    (leaf : nat) : option nat :=
  match check with
  | Current => Some leaf
  | Expired => if negb new_deployment && verified_at_expiry then Some leaf else None
  | Invalid => None
  end.

Definition use_holder retained current_tls presented committed_grant :=
  match retained with
  | Some leaf => current_tls && (leaf =? presented) && committed_grant
  | None => false
  end.

Theorem verified_expiry_preserves_holder_pin leaf :
  retain_holder false Expired true leaf = retain_holder true Current false leaf.
Proof. reflexivity. Qed.

Theorem expiry_does_not_enroll_or_authenticate leaf presented grant verified :
  retain_holder true Expired verified leaf = None /\
  use_holder (retain_holder false Expired verified leaf) false presented grant = false.
Proof. now destruct verified. Qed.

Theorem live_holder_still_requires_exact_current_credential retained live presented grant :
  use_holder retained live presented grant = true ->
  retained = Some presented /\ live = true /\ grant = true.
Proof.
  destruct retained as [leaf|]; [|discriminate]. simpl.
  rewrite !andb_true_iff, Nat.eqb_eq. intros [[H ->] G]. auto.
Qed.

(* The historical leaf stays in the journal seal. At operator ingress only,
   a different leaf must use the same enrolled key, issuer and subject and
   present a directly CA-authenticated client chain. A holder still uses exact
   leaf equality. TLS proof of key possession and the current quorum are
   separate premises; this model does not model certificates or consensus. *)
Definition operator_may_manage (enrolled : option nat)
    (presented : nat) (direct key issuer_subject live quorum : bool) :=
  match enrolled with
  | Some sealed => ((sealed =? presented) || (direct && key && issuer_subject)) && live && quorum
  | None => false
  end.

Theorem expired_operator_remains_pinned_but_cannot_manage pin presented direct key identity quorum :
  retain_holder false Expired true pin = Some pin /\
  operator_may_manage (retain_holder false Expired true pin) presented direct key identity false quorum = false.
Proof. simpl. rewrite andb_false_r. now split. Qed.

Theorem reissued_operator_needs_exact_key_and_direct_live_chain sealed presented direct key identity live quorum :
  sealed <> presented ->
  operator_may_manage (Some sealed) presented direct key identity live quorum = true ->
  direct = true /\ key = true /\ identity = true /\ live = true /\ quorum = true.
Proof.
  intro H. apply Nat.eqb_neq in H. simpl. rewrite H. simpl. rewrite !andb_true_iff. intuition.
Qed.

Theorem operator_reissue_without_quorum_cannot_manage enrolled presented direct key identity live :
  operator_may_manage enrolled presented direct key identity live false = false.
Proof. destruct enrolled; simpl; [apply andb_false_r | reflexivity]. Qed.

Theorem operator_reissue_cannot_add_enrollment presented direct key identity live quorum :
  operator_may_manage None presented direct key identity live quorum = false.
Proof. reflexivity. Qed.

(* The original endpoint roster is retained byte-for-byte; only currently
   authenticated routes can reach the existing two-of-three quorum. *)
Definition live_endpoint retained current_tls presented :=
  use_holder retained current_tls presented true.

Definition original_majority first second third :=
  (first && second) || (first && third) || (second && third).

Theorem expired_endpoint_keeps_pin_without_counting pin presented first second :
  retain_holder false Expired true pin = Some pin /\
  original_majority first second
    (live_endpoint (retain_holder false Expired true pin) false presented) = (first && second).
Proof. split; [reflexivity|now destruct first, second]. Qed.

(* Preflight time is sampled from the local clock. The validity window is
   inclusive and reporting a date conveys neither live TLS nor a quorum. *)
Definition preflight_expired (now not_after : nat) := not_after <? now.

Theorem preflight_expiry_after_last_valid_second now not_after :
  preflight_expired now not_after = true <-> not_after < now.
Proof. apply Nat.ltb_lt. Qed.

(* An optional, structurally valid reader pair does not own voter startup.
   These outcomes only choose the local listeners; they never release a
   grant or count a vote. Strict preflight and new enrollment reject expiry.
   Occupied optional ports are handled separately at runtime. *)
Inductive source_launch := RefuseVoter | VoterOnly | VoterAndSource.
Definition source_start (strict voter_current route_valid : bool) (source sink : holder_check) :=
  if voter_current && route_valid then
    match source, sink with
    | Current, Current => VoterAndSource
    | Invalid, _ | _, Invalid => RefuseVoter
    | _, _ => if strict then RefuseVoter else VoterOnly
    end
  else RefuseVoter.

Theorem expired_pair_reopens_only_the_voter source sink :
  (source = Expired \/ sink = Expired) -> source <> Invalid -> sink <> Invalid ->
  source_start false true true source sink = VoterOnly /\
  source_start true true true source sink = RefuseVoter.
Proof. destruct source, sink; simpl; intuition congruence. Qed.

Theorem optional_source_cannot_bypass_voter_admission strict route source sink :
  source_start strict false route source sink = RefuseVoter.
Proof. reflexivity. Qed.

(* The frame listener is a TLS server. Only the source additionally needs
   server purpose; both still need their own client verification. *)
Definition source_with_purpose strict voter_current route_valid server_auth source sink :=
  source_start strict voter_current (route_valid && server_auth) source sink.

Theorem client_only_source_cannot_start strict voter_current route_valid source sink :
  source_with_purpose strict voter_current route_valid false source sink = RefuseVoter.
Proof. now destruct voter_current, route_valid. Qed.

Theorem client_only_sink_can_pair_with_valid_source :
  source_with_purpose false true true true Current Current = VoterAndSource.
Proof. reflexivity. Qed.

(* Reader startup verifies the sealed source leaf for the configured peer
   name before opening local state or asking quorum for a grant. *)
Definition named_reader rows domain services reader source key current server_auth name_matches :=
  if current && server_auth && name_matches then
    reader_projection rows domain services reader source key
  else None.

Theorem wrong_source_name_refuses_before_reader_admission rows domain services reader source key current server_auth :
  named_reader rows domain services reader source key current server_auth false = None.
Proof. now destruct current, server_auth. Qed.

Theorem current_named_source_preserves_grant_gate rows domain services reader source key :
  writer_may_serve (named_reader rows domain services reader source key true true true) false = false.
Proof. apply reader_projection_needs_a_committed_grant. Qed.

Inductive source_state_directory := StatePresent | StateMissing | StateInvalid.

(* Checking the source's local state never edits the applied reservation view. *)
Definition check_source_state (strict : bool) state admission (view : reservation_view) :=
  (match state with
   | StatePresent => admission
   | StateMissing =>
       match admission with
       | RefuseVoter => RefuseVoter
       | _ => if strict then RefuseVoter else VoterOnly
       end
   | StateInvalid => RefuseVoter
   end, view).

Theorem missing_source_state_reopens_without_releasing_grants view :
  check_source_state false StateMissing VoterAndSource view = (VoterOnly, view) /\
  check_source_state true StateMissing VoterAndSource view = (RefuseVoter, view).
Proof. split; reflexivity. Qed.

Theorem missing_source_state_cannot_rescue_invalid_admission strict view :
  check_source_state strict StateMissing RefuseVoter view = (RefuseVoter, view).
Proof. reflexivity. Qed.

(* Required listeners are bound first. An occupied optional port is not a
   source grant operation, and does not relax validation or enrollment. *)
Definition bind_source (create required_ports occupied : bool) (validated : source_launch) :=
  if required_ports then
    match validated with
    | VoterAndSource => if occupied then if create then RefuseVoter else VoterOnly else VoterAndSource
    | other => other
    end
  else RefuseVoter.

Theorem occupied_source_port_reopens_only_the_voter :
  bind_source false true true VoterAndSource = VoterOnly /\
  bind_source true true true VoterAndSource = RefuseVoter.
Proof. split; reflexivity. Qed.

Theorem optional_source_port_cannot_bypass_required_bind create occupied validated :
  bind_source create false occupied validated = RefuseVoter.
Proof. reflexivity. Qed.

(* Certificate presentation changes a route, not its sealed admission record.
   Current TLS includes direct trust and the sealed server name for reissue. *)
Definition accepts_service original exact live direct key identity server_only :=
  live && (exact || (original && direct && key && identity && server_only)).

Theorem other_service_routes_still_require_the_exact_leaf exact live direct key identity role :
  accepts_service false exact live direct key identity role = (live && exact).
Proof. now destruct exact. Qed.

Theorem reissued_original_service_requires_current_matching_identity original live direct key identity role :
  accepts_service original false live direct key identity role = true ->
  original = true /\ live = true /\ direct = true /\ key = true /\ identity = true /\ role = true.
Proof. unfold accepts_service. simpl. rewrite !andb_true_iff. intuition. Qed.

Theorem renewed_service_alone_cannot_authorize original exact live direct key identity role :
  original_majority (accepts_service original exact live direct key identity role) false false = false.
Proof. unfold original_majority. now destruct (accepts_service original exact live direct key identity role). Qed.

(* An allowed reissue changes presentation, not the bound slot. Raft checks
   both actual leaf deadlines at the authenticated exchange boundary. *)
Definition consensus_identity original exact mutual direct key identity dns dual :=
  mutual && (exact || (original && direct && key && identity && dns && dual)).

Definition consensus_exchange authenticated now local_end peer_end :=
  authenticated && (now <=? local_end) && (now <=? peer_end).

Theorem other_consensus_routes_require_exact exact mutual direct key identity dns role :
  consensus_identity false exact mutual direct key identity dns role = (mutual && exact).
Proof. now destruct exact. Qed.

Theorem reissued_consensus_requires_original_identity original mutual direct key identity dns role :
  consensus_identity original false mutual direct key identity dns role = true ->
  original = true /\ mutual = true /\ direct = true /\ key = true /\
  identity = true /\ dns = true /\ role = true.
Proof. unfold consensus_identity. simpl. rewrite !andb_true_iff. intuition. Qed.

Theorem expired_presented_consensus_cannot_count authenticated now local_end peer_end :
  local_end < now \/ peer_end < now ->
  consensus_exchange authenticated now local_end peer_end = false.
Proof.
  unfold consensus_exchange. intros [H|H]; apply Nat.leb_gt in H;
    rewrite H; now rewrite !andb_false_r.
Qed.

Theorem one_renewed_consensus_cannot_confirm authenticated now local_end peer_end :
  original_majority (consensus_exchange authenticated now local_end peer_end) false false = false.
Proof. unfold original_majority. now destruct (consensus_exchange authenticated now local_end peer_end). Qed.

(* The local service descriptor always denotes the original committed
   operands. Renewal adds a final-membership gate, not a new route. *)
Definition accepts_promoted_reissue final_ exact_route live direct key identity server_only :=
  final_ && exact_route && accepts_service true false live direct key identity server_only.

Theorem no_promoted_reissue_before_final route live direct key identity role :
  accepts_promoted_reissue false route live direct key identity role = false.
Proof. reflexivity. Qed.

Theorem promoted_reissue_requires_exact_route_and_authenticated_identity final_ route live direct key identity role :
  accepts_promoted_reissue final_ route live direct key identity role = true ->
  final_ = true /\ route = true /\ live = true /\ direct = true /\ key = true /\ identity = true /\ role = true.
Proof. unfold accepts_promoted_reissue, accepts_service. simpl. rewrite !andb_true_iff. intuition. Qed.

Theorem renewed_promoted_endpoint_alone_cannot_confirm final_ route live direct key identity role :
  original_majority false false (accepts_promoted_reissue final_ route live direct key identity role) = false.
Proof. reflexivity. Qed.


(* Each receiving journal supplies its own phase and pin. The local DER
   is only a preimage of that pin, not an additional membership source. *)
Definition accepts_promoted_consensus final_ exact_route original_digest frontier exact mutual direct key identity dns dual :=
  exact_route && consensus_identity (final_ && original_digest && negb frontier)
    exact mutual direct key identity dns dual.

Theorem no_promoted_consensus_reissue_before_final route digest frontier mutual direct key identity dns dual :
  accepts_promoted_consensus false route digest frontier false mutual direct key identity dns dual = false.
Proof. unfold accepts_promoted_consensus, consensus_identity. now destruct route, mutual. Qed.

Theorem promoted_consensus_reissue_does_not_prove_frontier final_ route digest mutual direct key identity dns dual :
  accepts_promoted_consensus final_ route digest true false mutual direct key identity dns dual = false.
Proof. unfold accepts_promoted_consensus, consensus_identity. now destruct final_, route, digest, mutual. Qed.

Theorem promoted_consensus_reissue_requires_committed_digest final_ route digest frontier mutual direct key identity dns dual :
  accepts_promoted_consensus final_ route digest frontier false mutual direct key identity dns dual = true ->
  final_ = true /\ route = true /\ digest = true /\ frontier = false /\ mutual = true /\ direct = true /\
  key = true /\ identity = true /\ dns = true /\ dual = true.
Proof.
  unfold accepts_promoted_consensus, consensus_identity. simpl. rewrite !andb_true_iff.
  rewrite negb_true_iff. intuition.
Qed.

Theorem renewed_promoted_consensus_alone_cannot_confirm final_ route digest frontier mutual direct key identity dns dual now local_end peer_end :
  original_majority false false
    (consensus_exchange (accepts_promoted_consensus final_ route digest frontier false mutual direct key identity dns dual)
      now local_end peer_end) = false.
Proof. reflexivity. Qed.
