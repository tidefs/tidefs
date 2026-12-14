(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lists.List.

(* Pool UUID and volume name are independently checked before this rule.
   Boot identities and kernel disk sequences are represented by naturals. *)
Record Disk := disk { boot : nat; slot : nat; sequence : nat }.
Definition same_disk (record observed : Disk) : bool :=
  (boot record =? boot observed) && (slot record =? slot observed) &&
  (sequence record =? sequence observed).

Lemma same_disk_spec : forall record observed,
  same_disk record observed = true <-> record = observed.
Proof.
  intros [b d s] [b' d' s']; unfold same_disk; simpl.
  rewrite !andb_true_iff, !Nat.eqb_eq. split.
  - intros [[-> ->] ->]; reflexivity.
  - intros H; inversion H; auto.
Qed.

(* Exclusion says this caller holds exclusive Pool recovery admission and
   has verified a stale import owner. Eligibility is the independent kernel
   orphan/quiesce/queue/capacity check, not evidence of Pool identity. *)
Definition admit (exclusion eligible : bool) (record : option Disk)
    (observed : Disk) : bool :=
  match record with
  | Some expected => exclusion && eligible && same_disk expected observed
  | None => false
  end.

Theorem admitted_exact_disk : forall exclusion eligible record observed,
  admit exclusion eligible record observed = true ->
  exclusion = true /\ eligible = true /\ record = Some observed.
Proof.
  intros e q [expected|] observed H; simpl in H; try discriminate.
  apply andb_true_iff in H as [H D]. apply andb_true_iff in H as [E Q].
  apply same_disk_spec in D. now subst.
Qed.

Theorem exact_disk_does_not_depend_on_other_orphans : forall expected,
  admit true true (Some expected) expected = true.
Proof. intro d. simpl. apply same_disk_spec. reflexivity. Qed.

Theorem reused_slot_refused : forall b id previous current,
  previous <> current ->
  admit true true (Some (disk b id previous)) (disk b id current) = false.
Proof.
  intros b id prev curr H.
  change ((b =? b) && (id =? id) && (prev =? curr) = false).
  rewrite !Nat.eqb_refl. now apply Nat.eqb_neq.
Qed.

Theorem other_boot_refused : forall old now id s,
  old <> now -> admit true true (Some (disk old id s)) (disk now id s) = false.
Proof.
  intros old now id s H.
  change ((old =? now) && (id =? id) && (s =? s) = false).
  rewrite (proj2 (Nat.eqb_neq _ _) H). reflexivity.
Qed.

(* Publication before serving: a fresh export may see kernel START_DEV before
   recording the incarnation, but cannot run its backend until publication. *)
Inductive Phase := Starting | Recorded | Serving | Orphaned | Released.
Inductive Step : Phase -> Phase -> Prop :=
  | reject_unpublished : Step Starting Released
  | publish : Step Starting Recorded
  | serve : Step Recorded Serving
  | lose_owner : Step Serving Orphaned
  | recover : Step Orphaned Serving
  | refuse : Step Orphaned Orphaned
  | close : Step Serving Released.
Definition retains_record p :=
  match p with Recorded | Serving | Orphaned => true | _ => false end.

Theorem serving_requires_record : forall p,
  Step p Serving -> retains_record p = true.
Proof. intros p H; inversion H; reflexivity. Qed.

Theorem refusal_preserves_retry_record : forall d observed,
  admit true true (Some d) observed = false ->
  Step Orphaned Orphaned /\ admit true true (Some d) d = true.
Proof. intros d o H. split; [constructor|apply exact_disk_does_not_depend_on_other_orphans]. Qed.

Theorem unpublished_start_cannot_serve : forall next,
  Step Starting next -> next = Recorded \/ next = Released.
Proof. intros next H; inversion H; auto. Qed.

Print Assumptions unpublished_start_cannot_serve.
Print Assumptions admitted_exact_disk.
Print Assumptions exact_disk_does_not_depend_on_other_orphans.
Print Assumptions reused_slot_refused.
Print Assumptions other_boot_refused.
Print Assumptions serving_requires_record.
Print Assumptions refusal_preserves_retry_record.

(* The boot-local Pool authority marks a carrier claim before Linux can
   publish its recoverable disk. An ordinary predecessor is reapable only
   when its process incarnation is dead. Replacing either kind of record
   also needs the old record's exclusive lock to fence independent provider
   I/O. Both checks and replacement are under the import-directory lock. *)
Inductive PoolCustody := Free | Live | Reapable | CarrierRecovery (owner : nat).
Inductive PoolClaim := OrdinaryImport | NewCarrier | RecoverCarrier (owner : nat).
Definition claim_permitted (request : PoolClaim) (state : PoolCustody) : bool :=
  match request, state with
  | (OrdinaryImport | NewCarrier), (Free | Reapable) => true
  | RecoverCarrier expected, CarrierRecovery current => expected =? current
  | _, _ => false
  end.

Definition claim_admitted request state predecessor_exclusive :=
  claim_permitted request state &&
    match state with Free => true | _ => predecessor_exclusive end.

(* This decision selects a path, not custody. For fresh creation the
   unresolved flag means a record that fresh startup cannot replace; for
   takeover the separate flag means exact standalone recovery evidence.
   Neither an ACTIVE label nor an unreachable cached endpoint is authority. *)
Inductive AttachDecision := Route | Create | Recover | Refuse.
Definition choose_active_attach (reachable unresolved exact : bool)
    (custody : PoolCustody) : AttachDecision :=
  if reachable then Route else
    match custody with
    | CarrierRecovery _ => if exact then Recover else Refuse
    | Free | Reapable => if unresolved then Refuse else Create
    | Live => Refuse
    end.

Theorem new_disk_requires_normal_import reachable unresolved exact custody :
  choose_active_attach reachable unresolved exact custody = Create ->
  claim_permitted NewCarrier custody = true /\ reachable = false /\ unresolved = false.
Proof. destruct reachable, unresolved, exact, custody; simpl; intuition discriminate. Qed.

Theorem cold_pool_uses_new_disk : choose_active_attach false false false Free = Create.
Proof. reflexivity. Qed.

Theorem dead_ordinary_owner_allows_new_disk :
  choose_active_attach false false false Reapable = Create /\
  claim_admitted NewCarrier Reapable true = true.
Proof. auto. Qed.

Theorem pinned_predecessor_cannot_be_replaced request custody :
  custody <> Free -> claim_admitted request custody false = false.
Proof. destruct custody; unfold claim_admitted; intros; try contradiction; now rewrite andb_false_r. Qed.

Theorem unresolved_active_disk_never_creates reachable exact custody :
  choose_active_attach reachable true exact custody <> Create.
Proof. destruct reachable, exact, custody; discriminate. Qed.

Theorem same_boot_stale_carrier_keeps_exact_recovery owner unresolved :
  choose_active_attach false unresolved true (CarrierRecovery owner) = Recover /\
  choose_active_attach false unresolved false (CarrierRecovery owner) = Refuse.
Proof. auto. Qed.

Print Assumptions new_disk_requires_normal_import.
Print Assumptions cold_pool_uses_new_disk.
Print Assumptions dead_ordinary_owner_allows_new_disk.
Print Assumptions pinned_predecessor_cannot_be_replaced.
Print Assumptions unresolved_active_disk_never_creates.
Print Assumptions same_boot_stale_carrier_keeps_exact_recovery.

Theorem carrier_claim_requires_observed_dead_owner request owner :
  claim_permitted request (CarrierRecovery owner) = true ->
  request = RecoverCarrier owner.
Proof.
  destruct request; simpl; try discriminate.
  intros H; apply Nat.eqb_eq in H; now subst.
Qed.

Theorem recovery_cannot_create_custody owner state :
  claim_permitted (RecoverCarrier owner) state = true ->
  state = CarrierRecovery owner.
Proof.
  destruct state; simpl; try discriminate.
  intros H; apply Nat.eqb_eq in H; now subst.
Qed.

Theorem live_custody_never_replaced request :
  claim_permitted request Live = false.
Proof. now destruct request. Qed.

Theorem cold_pool_still_admits_both_carriers :
  claim_permitted OrdinaryImport Free = true /\ claim_permitted NewCarrier Free = true.
Proof. auto. Qed.

(* Crashing at either side of an atomic replacement of a carrier record
   leaves protection in place. Only successful clean release removes it. *)
Definition crash_during_carrier_takeover (replaced : bool) (old new : nat) :=
  if replaced then CarrierRecovery new else CarrierRecovery old.
Theorem ordinary_import_never_interposes_during_recovery replaced old new :
  claim_permitted OrdinaryImport (crash_during_carrier_takeover replaced old new) = false.
Proof. now destruct replaced. Qed.

Print Assumptions carrier_claim_requires_observed_dead_owner.
Print Assumptions recovery_cannot_create_custody.
Print Assumptions live_custody_never_replaced.
Print Assumptions cold_pool_still_admits_both_carriers.
Print Assumptions ordinary_import_never_interposes_during_recovery.

(* Normal standalone export first asks Linux to stop the exact disk only if
   it can simultaneously exclude new openers. A busy/unsupported reply is
   non-destructive; it does not enter the shutdown path. A successful stop
   still requires a backend barrier, disk deletion and Pool export. *)
Inductive StopDecision := Busy | Unsupported | Stopped.
Inductive ClosePhase := LiveDisk | StoppedDisk | DurableDisk | DeletedDisk | ExportedPool.
(* Successful close only. Failed durability or deletion may take the disk
   offline, but must not acknowledge Pool export. *)
Inductive CloseStep : ClosePhase -> ClosePhase -> Prop :=
  | try_stop : CloseStep LiveDisk StoppedDisk
  | final_barrier : CloseStep StoppedDisk DurableDisk
  | delete_disk : CloseStep DurableDisk DeletedDisk
  | export_pool : CloseStep DeletedDisk ExportedPool.

Definition decide_close (safe_stop has_openers : bool) : StopDecision * ClosePhase :=
  if safe_stop then
    if has_openers then (Busy, LiveDisk) else (Stopped, StoppedDisk)
  else (Unsupported, LiveDisk).

Theorem busy_close_retains_live_disk : decide_close true true = (Busy, LiveDisk).
Proof. reflexivity. Qed.

Theorem unsupported_close_preserves_disk openers :
  decide_close false openers = (Unsupported, LiveDisk).
Proof. reflexivity. Qed.

Theorem successful_close_excludes_openers safe_stop openers :
  decide_close safe_stop openers = (Stopped, StoppedDisk) ->
  safe_stop = true /\ openers = false.
Proof. destruct safe_stop, openers; intuition discriminate. Qed.

Theorem export_requires_disk_deletion p : CloseStep p ExportedPool -> p = DeletedDisk.
Proof. intros H; inversion H; reflexivity. Qed.

Theorem deletion_requires_final_barrier p : CloseStep p DeletedDisk -> p = DurableDisk.
Proof. intros H; inversion H; reflexivity. Qed.

Print Assumptions busy_close_retains_live_disk.
Print Assumptions unsupported_close_preserves_disk.
Print Assumptions successful_close_excludes_openers.
Print Assumptions export_requires_disk_deletion.
Print Assumptions deletion_requires_final_barrier.

(* Evidence is kernel control completion for the recorded ID in this boot,
   not a missing /dev node. This decision never deletes or starts that ID. *)
Inductive SlotObservation := ExactDisk | NoSlot | OtherOrUnknown.
Inductive ResumeAction := ResumeDisk | AllocateFresh | RefuseResume.

Definition recover_attachment (matching_record : bool) (view : SlotObservation) :=
  if matching_record then
    match view with
    | ExactDisk => ResumeDisk
    | NoSlot => AllocateFresh
    | OtherOrUnknown => RefuseResume
    end
  else RefuseResume.

Theorem new_disk_requires_retired_slot record view :
  recover_attachment record view = AllocateFresh -> record = true /\ view = NoSlot.
Proof. destruct record, view; simpl; intuition discriminate. Qed.

Theorem exact_disk_retains_incarnation : recover_attachment true ExactDisk = ResumeDisk.
Proof. reflexivity. Qed.

Theorem uncertain_slot_refuses record : recover_attachment record OtherOrUnknown = RefuseResume.
Proof. now destruct record. Qed.

Theorem retired_disk_still_excludes_ordinary_import old new replaced :
  recover_attachment true NoSlot = AllocateFresh /\
  claim_permitted OrdinaryImport (crash_during_carrier_takeover replaced old new) = false.
Proof. split; [reflexivity | apply ordinary_import_never_interposes_during_recovery]. Qed.

Print Assumptions new_disk_requires_retired_slot.
Print Assumptions exact_disk_retains_incarnation.
Print Assumptions uncertain_slot_refuses.
Print Assumptions retired_disk_still_excludes_ordinary_import.

(* The first disk is the only one with a same-boot recovery record. A
   sibling is an ordinary non-reissue disk served by the same Pool owner.
   Linux retirement and rejection of old-descriptor I/O are carrier facts. *)
Inductive CarrierRole := Original | Sibling.
Definition resume_carrier role record view :=
  match role with
  | Original => recover_attachment record view
  | Sibling => RefuseResume
  end.

Theorem only_original_resumes_an_incarnation role record view :
  resume_carrier role record view = ResumeDisk -> role = Original.
Proof. now destruct role. Qed.

(* An attachment occupies a slot in the owner from reservation through
   drain. Normal export can ask Linux to stop the original only when the
   owner holds admission closed and no sibling is still admitted. *)
Definition can_request_normal_stop (active : list CarrierRole) :=
  forallb (fun role => match role with Original => true | Sibling => false end) active.

Theorem normal_stop_refuses_any_active_sibling active :
  In Sibling active -> can_request_normal_stop active = false.
Proof.
  intros H. destruct (can_request_normal_stop active) eqn:E; [|reflexivity].
  unfold can_request_normal_stop in E. rewrite forallb_forall in E.
  specialize (E Sibling H). discriminate.
Qed.

(* The owner retires exactly its original attachment when its loop ends.
   A sibling still owes its independent completion. A failed drain cannot
   be replaced by success from any other carrier. *)
Definition original_has_stopped (active : list CarrierRole) :=
  filter (fun role => match role with Original => false | Sibling => true end) active.
Definition permits_clean_label (active : list CarrierRole) (original_ok sibling_ok : bool) :=
  match active with nil => original_ok && sibling_ok | _ => false end.

Theorem original_completion_does_not_remove_sibling active :
  In Sibling active -> In Sibling (original_has_stopped active).
Proof. intros H. unfold original_has_stopped. apply filter_In. auto. Qed.

Theorem any_admitted_carrier_prevents_clean_label active original_ok sibling_ok :
  active <> nil -> permits_clean_label active original_ok sibling_ok = false.
Proof. destruct active; intuition. Qed.

Theorem any_failed_carrier_prevents_clean_label active original_ok sibling_ok :
  original_ok = false \/ sibling_ok = false ->
  permits_clean_label active original_ok sibling_ok = false.
Proof. destruct active; simpl; intros [H | H]; rewrite ?H, ?andb_false_r; reflexivity. Qed.

Print Assumptions only_original_resumes_an_incarnation.
Print Assumptions normal_stop_refuses_any_active_sibling.
Print Assumptions original_completion_does_not_remove_sibling.
Print Assumptions any_admitted_carrier_prevents_clean_label.
Print Assumptions any_failed_carrier_prevents_clean_label.

Definition admit_sibling serving closing := serving && negb closing.

Theorem sibling_requires_serving_original serving closing :
  admit_sibling serving closing = true -> serving = true /\ closing = false.
Proof. destruct serving, closing; simpl; intuition discriminate. Qed.

Print Assumptions sibling_requires_serving_original.

(* On safe-stop kernels every admitted sibling continues serving while its
   requested stop is refused. The original's close only requests those
   stops; it does not attest that any sibling's Linux disk stopped. *)
Inductive SiblingStop := SiblingServing | SiblingStopPending | SiblingDraining | SiblingClosed.

Inductive SiblingStopStep : SiblingStop -> SiblingStop -> Prop :=
  | request_sibling_stop : SiblingStopStep SiblingServing SiblingStopPending
  | sibling_stop_refused : SiblingStopStep SiblingStopPending SiblingStopPending
  | kernel_stopped_sibling : SiblingStopStep SiblingStopPending SiblingDraining
  | sibling_closed_cleanly : SiblingStopStep SiblingDraining SiblingClosed.

Definition sibling_serves state :=
  match state with SiblingServing | SiblingStopPending => true | _ => false end.

Theorem sibling_refusal_preserves_serving :
  SiblingStopStep SiblingStopPending SiblingStopPending /\
  sibling_serves SiblingStopPending = true.
Proof. split; [constructor | reflexivity]. Qed.

Theorem pending_sibling_cannot_skip_kernel_stop next :
  SiblingStopStep SiblingStopPending next ->
  sibling_serves next = false -> next = SiblingDraining.
Proof. intros Hstate Hserves. inversion Hstate; subst; discriminate || reflexivity. Qed.

Theorem only_drained_sibling_reports_clean_close previous :
  SiblingStopStep previous SiblingClosed -> previous = SiblingDraining.
Proof. intros H. now inversion H. Qed.

Print Assumptions sibling_refusal_preserves_serving.
Print Assumptions pending_sibling_cannot_skip_kernel_stop.
Print Assumptions only_drained_sibling_reports_clean_close.

(* The PID claim continues to exclude ordinary import throughout this
   boot-local protocol. Before taking a fresh claim, publish Starting with
   the boot, exact Pool and volume, and an allocation token. ADD uses only
   that token. After START, atomically replace Starting with exact disk
   identity before handing any requests to the storage backend. A crash
   during replacement leaves either recoverable record, never neither. *)
Inductive DiskRecord := Missing | Pending (token : nat) | Published (disk : Disk).
Inductive StartupStep : DiskRecord -> DiskRecord -> Prop :=
  | arm_allocate token : StartupStep Missing (Pending token)
  | add_and_start token : StartupStep (Pending token) (Pending token)
  | retire_and_rearm old next : StartupStep (Pending old) (Pending next)
  | publish_started token disk : StartupStep (Pending token) (Published disk).

(* Once the initial live route and host preflight have passed, metadata
   preparation gates all standalone custody changes, including retiring
   a slot for a predecessor. The gate grants no authority on its own. *)
Definition after_metadata_setup (prepared : bool)
    (before next : PoolCustody * DiskRecord * SlotObservation) :=
  if prepared then next else before.

Theorem failed_metadata_setup_preserves_custody before next :
  after_metadata_setup false before next = before.
Proof. reflexivity. Qed.

Print Assumptions failed_metadata_setup_preserves_custody.

(* Setup refused before ADD_DEV. A successful fresh release allows removing
   the boot-local record; takeover and failed release retain recovery state. *)
Definition unwind_startup_record (takeover released : bool) (record : DiskRecord) :=
  match record with
  | Pending _ => if negb takeover && released then Missing else record
  | _ => record
  end.

Theorem released_fresh_startup_retires_pending token :
  unwind_startup_record false true (Pending token) = Missing.
Proof. reflexivity. Qed.

Theorem failed_startup_preserves_record takeover released record :
  takeover = true \/ released = false ->
  unwind_startup_record takeover released record = record.
Proof. destruct record, takeover, released; simpl; intuition discriminate. Qed.

Print Assumptions released_fresh_startup_retires_pending.
Print Assumptions failed_startup_preserves_record.

(* The standalone directory lock serializes this decision with other
   standalone attaches. A pending token without a carrier claim cannot
   have allocated. A published record can outlive successful deletion
   and claim release. Fresh startup can ignore it only when same-boot
   kernel control confirms no slot. The next ADD allocates its own ID;
   this observation does not grant custody of the old ID. The name is
   checked in carrier takeover, not in this fresh-start decision. *)
Definition fresh_startup_record (carrier_claim : bool) (record : option DiskRecord)
    (slot : SlotObservation) : bool :=
  match record, slot with
  | Some Missing, _ | Some (Pending _), _ | Some (Published _), NoSlot => negb carrier_claim
  | _, _ => false
  end.

Theorem unclaimed_pending_allows_retry token slot :
  fresh_startup_record false (Some (Pending token)) slot = true.
Proof. reflexivity. Qed.

Theorem claimed_startup_not_overwritten record slot :
  fresh_startup_record true record slot = false.
Proof. destruct record as [[|token|disk]|], slot; reflexivity. Qed.

Theorem unclaimed_retired_disk_allows_fresh_attach disk :
  choose_active_attach false
    (negb (fresh_startup_record false (Some (Published disk)) NoSlot))
    false Reapable = Create.
Proof. reflexivity. Qed.

Theorem unclaimed_published_requires_retired_slot claim disk slot :
  fresh_startup_record claim (Some (Published disk)) slot = true ->
  claim = false /\ slot = NoSlot.
Proof. destruct claim, slot; simpl; intuition discriminate. Qed.

Theorem invalid_startup_not_overwritten claim slot :
  fresh_startup_record claim None slot = false.
Proof. now destruct slot. Qed.

Print Assumptions unclaimed_pending_allows_retry.
Print Assumptions claimed_startup_not_overwritten.
Print Assumptions unclaimed_retired_disk_allows_fresh_attach.
Print Assumptions unclaimed_published_requires_retired_slot.
Print Assumptions invalid_startup_not_overwritten.

Definition may_dispatch (record : DiskRecord) : bool :=
  match record with Published _ => true | _ => false end.

Definition retire_candidate (dead_claim same_identity : bool) (record : DiskRecord)
    (observed_token : nat) : bool :=
  match record with
  | Pending expected => dead_claim && same_identity && (expected =? observed_token)
  | _ => false
  end.

Theorem no_dispatch_before_disk_publication token :
  may_dispatch (Pending token) = false.
Proof. reflexivity. Qed.

Theorem pending_retirement_requires_exact_token dead identity record observed :
  retire_candidate dead identity record observed = true ->
  dead = true /\ identity = true /\ record = Pending observed.
Proof.
  destruct record as [|token|disk]; simpl; try discriminate.
  rewrite andb_true_iff, andb_true_iff, Nat.eqb_eq. intros [[-> ->] ->]. auto.
Qed.

Theorem published_disk_never_uses_pending_retirement dead identity disk observed :
  retire_candidate dead identity (Published disk) observed = false.
Proof. reflexivity. Qed.

Theorem startup_replacement_never_loses_record old next :
  StartupStep old next -> next <> Missing.
Proof. intros H; inversion H; discriminate. Qed.

Print Assumptions no_dispatch_before_disk_publication.
Print Assumptions pending_retirement_requires_exact_token.
Print Assumptions published_disk_never_uses_pending_retirement.
Print Assumptions startup_replacement_never_loses_record.

(* Queue bounds are decided by ublk's ADD_DEV specification before this
   owner is allowed to change either boot-local custody or Pool media.
   The same request check precedes registration with a reachable owner.
   A valid request still owes the independent disk checks in admit. *)
Inductive AttachAdmission := FreshPool | StalePool | LivePool.
Inductive AdmissionEffect := ChangeCustody | RetireStaleSlot | RecoverWritablePool
                           | RegisterLiveExport.

Inductive QueueAdmittedEffect (queue_valid : bool)
    : AttachAdmission -> AdmissionEffect -> Prop :=
  | arm_valid_pool : queue_valid = true -> QueueAdmittedEffect queue_valid FreshPool ChangeCustody
  | replace_valid_pool : queue_valid = true -> QueueAdmittedEffect queue_valid StalePool ChangeCustody
  | retire_valid_stale_slot : queue_valid = true -> QueueAdmittedEffect queue_valid StalePool RetireStaleSlot
  | recover_valid_fresh_pool : queue_valid = true -> QueueAdmittedEffect queue_valid FreshPool RecoverWritablePool
  | recover_valid_stale_pool : queue_valid = true -> QueueAdmittedEffect queue_valid StalePool RecoverWritablePool
  | register_valid_export : queue_valid = true -> QueueAdmittedEffect queue_valid LivePool RegisterLiveExport.

Theorem invalid_queue_has_no_admission_effect owner effect :
  ~ QueueAdmittedEffect false owner effect.
Proof. intro H. inversion H; discriminate. Qed.

Print Assumptions invalid_queue_has_no_admission_effect.

(* Refusing before allocation and deleting an exact unstarted slot are
   distinct positive observations. An absent successful ADD report is not
   evidence that ADD had no effect. These observations and whether START
   was attempted are transport premises, not facts about Linux proved here. *)
Inductive AttachedFinish := AttachedStopped | AttachedStartupRefused | AttachedFailed.

Definition finish_attachment
    (fresh start_attempted allocation_refused created removed clean : bool)
    : AttachedFinish :=
  if fresh && negb start_attempted && (allocation_refused || (created && removed))
  then AttachedStartupRefused else if clean then AttachedStopped else AttachedFailed.

Definition attach_succeeded (finish : AttachedFinish) : bool :=
  match finish with AttachedStopped => true | _ => false end.

Definition attach_drain_ok (finish : AttachedFinish) : bool :=
  match finish with AttachedFailed => false | _ => true end.

Theorem removed_unstarted_slot_is_not_failed_drain :
  let finish := finish_attachment true false false true true false in
  attach_succeeded finish = false /\ attach_drain_ok finish = true.
Proof. simpl; auto. Qed.

Theorem refused_allocation_is_not_failed_drain :
  let finish := finish_attachment true false true false false false in
  attach_succeeded finish = false /\ attach_drain_ok finish = true.
Proof. simpl; auto. Qed.

Theorem uncertain_or_attempted_startup_failure_still_fails_drain fresh attempted refused created removed :
  fresh = false \/ attempted = true \/ (refused = false /\ (created = false \/ removed = false)) ->
  attach_drain_ok (finish_attachment fresh attempted refused created removed false) = false.
Proof.
  unfold attach_drain_ok, finish_attachment.
  intros [-> | [-> | [-> [-> | ->]]]]; simpl; rewrite ?andb_false_r; reflexivity.
Qed.

Print Assumptions removed_unstarted_slot_is_not_failed_drain.
Print Assumptions refused_allocation_is_not_failed_drain.
Print Assumptions uncertain_or_attempted_startup_failure_still_fails_drain.

(* The same transport outcome can release a fresh standalone claim, but
   cannot release custody of a previous disk in takeover. A started but
   unpublished disk has its own existing cleanup evidence. Neither proof
   overrides a failed sibling drain. *)
Definition standalone_may_export (fresh unpublished_removed siblings_clean : bool)
    (finish : AttachedFinish) : bool :=
  siblings_clean && (attach_succeeded finish || unpublished_removed ||
    (fresh && match finish with AttachedStartupRefused => true | _ => false end)).

Theorem removed_unstarted_slot_releases_fresh_claim :
  let finish := finish_attachment true false false true true false in
  attach_succeeded finish = false /\ standalone_may_export true false true finish = true.
Proof. simpl; auto. Qed.

Theorem failed_startup_preserves_claim fresh :
  standalone_may_export fresh false true AttachedFailed = false.
Proof. now destruct fresh. Qed.

Theorem unstarted_refusal_cannot_release_takeover :
  standalone_may_export false false true AttachedStartupRefused = false.
Proof. reflexivity. Qed.

(* The observed boundary is set before any attempt to allocate, even if
   the transport returns an error instead of its normal report. *)
Definition early_startup_error fresh_slot allocation_attempted :=
  if fresh_slot && negb allocation_attempted
  then AttachedStartupRefused else AttachedFailed.

Theorem early_startup_error_releases_only_fresh_custody
    fresh_pool fresh_slot attempted siblings_clean :
  standalone_may_export fresh_pool false siblings_clean
    (early_startup_error fresh_slot attempted) = true <->
  fresh_pool = true /\ fresh_slot = true /\ attempted = false /\ siblings_clean = true.
Proof. destruct fresh_pool, fresh_slot, attempted, siblings_clean; simpl; intuition discriminate. Qed.

Theorem sibling_error_withholds_standalone_export fresh removed finish :
  standalone_may_export fresh removed false finish = false.
Proof. reflexivity. Qed.

Print Assumptions removed_unstarted_slot_releases_fresh_claim.
Print Assumptions failed_startup_preserves_claim.
Print Assumptions unstarted_refusal_cannot_release_takeover.
Print Assumptions early_startup_error_releases_only_fresh_custody.
Print Assumptions sibling_error_withholds_standalone_export.

(* The serving loop has returned and releases its queue before kernel cleanup.
   A fresh mounted slot is guarded from ADD through cleanup. STOP is distinct
   from waiting for all block references to go away. Given an exact DEAD
   slot, an async removal may retire the carrier without proving that the
   last old descriptor closed. Linux's delivery and slot identity are premises. *)
Inductive QueueEnd := BeforeStart | RequestedStop | LostServingQueue.
Inductive SlotCleanup := ExistingCleanup | RetireDeadAsync | RetainUnprovedSlot.

Definition select_slot_cleanup (ended : QueueEnd) (fresh_guard exact_dead : bool)
    : SlotCleanup :=
  match ended, fresh_guard with
  | LostServingQueue, true =>
      if exact_dead then RetireDeadAsync else RetainUnprovedSlot
  | _, _ => ExistingCleanup
  end.

Theorem failed_queue_never_waits_for_descriptor exact_dead :
  select_slot_cleanup LostServingQueue true exact_dead <> ExistingCleanup.
Proof. destruct exact_dead; discriminate. Qed.

Theorem asynchronous_cleanup_requires_failed_exact_fresh_slot ended guard dead :
  select_slot_cleanup ended guard dead = RetireDeadAsync ->
  ended = LostServingQueue /\ guard = true /\ dead = true.
Proof. destruct ended, guard, dead; simpl; try discriminate; auto. Qed.

Definition released_cleanly (cleanup : SlotCleanup) (stopped sync_delete flushed : bool) :=
  match cleanup with
  | ExistingCleanup => stopped && sync_delete && flushed
  | _ => false
  end.

Theorem async_retirement_is_not_clean_close dead stopped sync_delete flushed :
  released_cleanly (select_slot_cleanup LostServingQueue true dead)
    stopped sync_delete flushed = false.
Proof. now destruct dead. Qed.

Print Assumptions failed_queue_never_waits_for_descriptor.
Print Assumptions asynchronous_cleanup_requires_failed_exact_fresh_slot.
Print Assumptions async_retirement_is_not_clean_close.

(* If a safe-stop worker still owns the request on fatal queue exit, release
   the data ring and join that worker before inspecting the slot. Neither its
   result nor asynchronous retirement supplies clean Pool close evidence. *)
Definition slot_after_failed_queue_with_stop
    (worker_joined fresh_guard exact_dead : bool) : SlotCleanup :=
  if worker_joined && fresh_guard
  then select_slot_cleanup LostServingQueue true exact_dead
  else RetainUnprovedSlot.

Theorem failed_queue_with_stop_retires_only_joined_exact_dead_fresh
    joined fresh dead :
  slot_after_failed_queue_with_stop joined fresh dead = RetireDeadAsync ->
  joined = true /\ fresh = true /\ dead = true.
Proof. now destruct joined, fresh, dead; simpl; try discriminate. Qed.

Theorem failed_queue_with_stop_has_no_second_stop_or_clean_close
    joined fresh dead stopped sync_delete flushed :
  let cleanup := slot_after_failed_queue_with_stop joined fresh dead in
  cleanup <> ExistingCleanup /\
  released_cleanly cleanup stopped sync_delete flushed = false.
Proof. now destruct joined, fresh, dead; simpl; split. Qed.

Print Assumptions failed_queue_with_stop_retires_only_joined_exact_dead_fresh.
Print Assumptions failed_queue_with_stop_has_no_second_stop_or_clean_close.

(* Queue cancellation and the final character-device release can complete
   separately. While that exact slot is still live, another observation is
   allowed within the budget. A mismatch ends observation, not custody. *)
Inductive FailedSlotObservation := ExactLive | ExactDead | SlotUnproved.

Fixpoint observe_retirable_slot (observations : list FailedSlotObservation) : bool :=
  match observations with
  | nil => false
  | ExactDead :: _ => true
  | ExactLive :: rest => observe_retirable_slot rest
  | SlotUnproved :: _ => false
  end.

Theorem no_failed_slot_retirement_without_exact_dead observations :
  observe_retirable_slot observations = true -> List.In ExactDead observations.
Proof.
  induction observations as [|head rest IH]; simpl; [discriminate|].
  destruct head; simpl; auto; discriminate.
Qed.

Theorem failed_slot_observation_cannot_skip_unproved rest :
  observe_retirable_slot (SlotUnproved :: rest) = false.
Proof. reflexivity. Qed.

Print Assumptions no_failed_slot_retirement_without_exact_dead.
Print Assumptions failed_slot_observation_cannot_skip_unproved.
