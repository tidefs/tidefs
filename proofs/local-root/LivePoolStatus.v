(* Mounted status reports only independent observations made by the owner.
   Failure to obtain trusted identity/topology is not a partial status report.
   A successful status query is not a certificate of data integrity. *)
From Stdlib Require Import String.

Inductive Observation (A : Type) :=
| Measured (value : A)
| Unavailable (reason : string)
| NotApplicable.
Arguments Measured {A} _.
Arguments Unavailable {A} _.
Arguments NotApplicable {A}.

Section Status.
  Context {Authority Physical Carrier : Type}.

  Definition report (authority : option Authority) (physical : Observation Physical)
      (carrier : Observation Carrier) :=
    match authority with
    | Some identity_and_topology => Some (identity_and_topology, physical, carrier)
    | None => None
    end.

  Theorem unavailable_carrier_keeps_authority_and_physical : forall owner physical reason,
      report (Some owner) physical (Unavailable reason) =
      Some (owner, physical, Unavailable reason).
  Proof. reflexivity. Qed.

  Theorem unavailable_physical_keeps_authority_and_carrier : forall owner carrier reason,
      report (Some owner) (Unavailable reason) carrier =
      Some (owner, Unavailable reason, carrier).
  Proof. reflexivity. Qed.

  Theorem failed_observation_cannot_report_a_measurement : forall owner physical reason value paired,
      report (Some owner) physical (Unavailable reason) <>
      Some (owner, paired, Measured value).
  Proof. intros owner physical reason value paired H; discriminate H. Qed.

  Theorem absent_authority_never_yields_a_report : forall physical carrier,
      report None physical carrier = None.
  Proof. reflexivity. Qed.
End Status.

Section Admission.
  Context {Authority Physical Carrier : Type}.

  Inductive StatusReply :=
  | Busy
  | Report (result : option (Authority * Observation Physical * Observation Carrier)).

  (* None means the mounted owner was not acquired. Do not wait, substitute
     an offline observation, or report a previous owner's measurements. *)
  Definition observe (acquired : option Authority) (physical : Observation Physical)
      (carrier : Observation Carrier) :=
    match acquired with
    | None => Busy
    | Some owner => Report (report (Some owner) physical carrier)
    end.

  Theorem held_owner_returns_busy physical carrier : observe None physical carrier = Busy.
  Proof. reflexivity. Qed.

  Theorem successful_retry_uses_only_current_measurements owner physical carrier :
    observe (Some owner) physical carrier = Report (Some (owner, physical, carrier)).
  Proof. reflexivity. Qed.
  Inductive RuntimeLock := Acquired (owner : Authority) | Held | Poisoned.
  Definition observe_runtime (lock : RuntimeLock) (physical : Observation Physical)
      (carrier : Observation Carrier) : option StatusReply :=
    match lock with
    | Acquired owner => Some (observe (Some owner) physical carrier)
    | Held => Some (observe None physical carrier)
    | Poisoned => None
    end.

  Theorem held_runtime_is_retryable physical carrier :
    observe_runtime Held physical carrier = Some Busy.
  Proof. reflexivity. Qed.

  Theorem poisoned_runtime_is_not_retryable physical carrier :
    observe_runtime Poisoned physical carrier = None.
  Proof. reflexivity. Qed.

End Admission.

Section Catalog.
  Context {Catalog Mounts Capacity : Type}.

  Definition selected (previous candidate : Catalog) (durable : bool) :=
    if durable then candidate else previous.

  (* The live inventory observes the selected catalog and current mount
     registrations. A capacity sample is optional, not authority to list. *)
  Definition inventory (catalog : Catalog) (mounts : Mounts)
      (sample : option Capacity) := (catalog, mounts, sample).

  Theorem held_writer_preserves_catalog_and_mounts catalog mounts :
    inventory catalog mounts None = (catalog, mounts, None).
  Proof. reflexivity. Qed.

  Theorem unpublished_catalog_never_listed previous candidate mounts sample :
    inventory (selected previous candidate false) mounts sample =
      inventory previous mounts sample.
  Proof. reflexivity. Qed.
End Catalog.

Print Assumptions held_writer_preserves_catalog_and_mounts.
Print Assumptions unpublished_catalog_never_listed.

Print Assumptions unavailable_carrier_keeps_authority_and_physical.
Print Assumptions unavailable_physical_keeps_authority_and_carrier.
Print Assumptions failed_observation_cannot_report_a_measurement.
Print Assumptions absent_authority_never_yields_a_report.
Print Assumptions held_owner_returns_busy.
Print Assumptions successful_retry_uses_only_current_measurements.
Print Assumptions held_runtime_is_retryable.
Print Assumptions poisoned_runtime_is_not_retryable.

(* The store accounts for each counted key when its index entry changes.
   Internal entries contribute zero objects and zero bytes. Observing these
   exact totals does not require iterating the index again. *)
From Stdlib Require Import Arith Lia.

Section CountedIndex.
  Definition replace_total (rest old new : nat) := (rest + old) - old + new.

  Theorem replacing_counted_entry_preserves_total rest old new :
    replace_total rest old new = rest + new.
  Proof. unfold replace_total; lia. Qed.

  Theorem counted_totals_match_recount
      rest_objects rest_bytes previous_objects previous_bytes next_objects next_bytes :
    (replace_total rest_objects previous_objects next_objects,
     replace_total rest_bytes previous_bytes next_bytes) =
    (rest_objects + next_objects, rest_bytes + next_bytes).
  Proof. now rewrite !replacing_counted_entry_preserves_total. Qed.
End CountedIndex.

(* Each indexed mount yields one observation. Count failures even after
   a previous failure made the numeric total unavailable. *)
From Stdlib Require Import List.
Import ListNotations.

Fixpoint sampled_mounts (mounts : list (option nat)) : nat :=
  match mounts with
  | [] => 0
  | Some _ :: rest => S (sampled_mounts rest)
  | None :: rest => sampled_mounts rest
  end.

Fixpoint unavailable_mounts (mounts : list (option nat)) : nat :=
  match mounts with
  | [] => 0
  | Some _ :: rest => unavailable_mounts rest
  | None :: rest => S (unavailable_mounts rest)
  end.

Fixpoint pool_cache_activity (mounts : list (option nat)) (retired : option nat) : option nat :=
  match mounts with
  | [] => retired
  | Some current :: rest => option_map (Nat.add current) (pool_cache_activity rest retired)
  | None :: _ => None
  end.

Theorem coverage_accounts_for_each_mount mounts :
  sampled_mounts mounts + unavailable_mounts mounts = length mounts.
Proof. induction mounts as [|[sample|] rest IH]; simpl; lia. Qed.

Theorem pool_total_requires_complete_cache_sampling mounts retired :
  pool_cache_activity mounts retired <> None <->
    unavailable_mounts mounts = 0 /\ retired <> None.
Proof.
  induction mounts as [|[sample|] rest IH]; simpl.
  - tauto.
  - destruct (pool_cache_activity rest retired) eqn:Result; simpl in *.
    + split; [intros _; apply IH; discriminate | intros _; discriminate].
    + split; [tauto | intros Complete; apply IH in Complete; contradiction Complete; reflexivity].
  - split; [tauto | intros [Impossible _]; discriminate].
Qed.

Print Assumptions coverage_accounts_for_each_mount.
Print Assumptions pool_total_requires_complete_cache_sampling.

(* Detailed status reports the exact closed-mount contribution separately.
   A failed live sample cannot erase it, and missing retirement isn't zero. *)
Definition detailed_read_activity mounts retired :=
  (pool_cache_activity mounts retired, retired).

Theorem detailed_status_preserves_retired_when_live_is_unavailable mounts retired :
  unavailable_mounts mounts <> 0 ->
  detailed_read_activity mounts retired = (None, retired).
Proof.
  intro Miss.
  unfold detailed_read_activity.
  destruct (pool_cache_activity mounts retired) eqn:Total; [|reflexivity].
  exfalso. apply Miss.
  apply (proj1 (pool_total_requires_complete_cache_sampling mounts retired)).
  rewrite Total. discriminate.
Qed.

Theorem detailed_status_reports_only_retired_after_last_join retired :
  detailed_read_activity [] retired = (retired, retired).
Proof. reflexivity. Qed.

Print Assumptions detailed_status_preserves_retired_when_live_is_unavailable.
Print Assumptions detailed_status_reports_only_retired_after_last_join.

(* Refine failed live samples using the result of the same try-lock.
   Keep both failure reasons absent in the existing aggregate model. *)
Inductive CacheLockSample :=
| CacheSampled (activity : nat)
| CacheBusy
| CachePoisoned.

Definition sample_value sample :=
  match sample with
  | CacheSampled activity => Some activity
  | _ => None
  end.

Fixpoint busy_mounts (mounts : list CacheLockSample) : nat :=
  match mounts with
  | [] => 0
  | CacheBusy :: rest => S (busy_mounts rest)
  | _ :: rest => busy_mounts rest
  end.

Fixpoint poisoned_mounts (mounts : list CacheLockSample) : nat :=
  match mounts with
  | [] => 0
  | CachePoisoned :: rest => S (poisoned_mounts rest)
  | _ :: rest => poisoned_mounts rest
  end.

Theorem missed_cache_samples_partition_by_lock_result mounts :
  unavailable_mounts (map sample_value mounts) =
    busy_mounts mounts + poisoned_mounts mounts.
Proof. induction mounts as [|[activity| |] rest IH]; simpl; lia. Qed.

Theorem either_lock_failure_withholds_cache_total mounts retired :
  pool_cache_activity (map sample_value mounts) retired <> None <->
    busy_mounts mounts = 0 /\ poisoned_mounts mounts = 0 /\ retired <> None.
Proof.
  rewrite pool_total_requires_complete_cache_sampling.
  rewrite missed_cache_samples_partition_by_lock_result.
  split.
  - intros [NoMisses Retired]. repeat split; try lia; exact Retired.
  - intros [NoBusy [NoPoison Retired]]. split; [lia | exact Retired].
Qed.

Print Assumptions missed_cache_samples_partition_by_lock_result.
Print Assumptions either_lock_failure_withholds_cache_total.

(* Payload and GETATTR use the same coverage rule on separate samples. *)
Definition cache_totals reads attrs retired_reads retired_attrs :=
  (pool_cache_activity reads retired_reads, pool_cache_activity attrs retired_attrs).

Theorem getattr_unavailable_keeps_complete_read_total reads attrs retired_reads retired_attrs :
  unavailable_mounts reads = 0 -> retired_reads <> None ->
  unavailable_mounts attrs <> 0 \/ retired_attrs = None ->
  exists total, cache_totals reads attrs retired_reads retired_attrs = (Some total, None).
Proof.
  intros Live Retired Failed.
  assert (Read := proj2 (pool_total_requires_complete_cache_sampling reads retired_reads)
    (conj Live Retired)).
  assert (Attr : pool_cache_activity attrs retired_attrs = None).
  { destruct (pool_cache_activity attrs retired_attrs) eqn:E; [|reflexivity].
    assert (Complete : pool_cache_activity attrs retired_attrs <> None) by congruence.
    apply pool_total_requires_complete_cache_sampling in Complete. tauto. }
  unfold cache_totals. rewrite Attr.
  destruct (pool_cache_activity reads retired_reads); [eauto | contradiction].
Qed.

Print Assumptions getattr_unavailable_keeps_complete_read_total.

(* Live gauges require every live mount, but no retired samples. The
   lifetime activity uses the same live coverage and the retirement tally. *)
Definition read_cache_coverage (mounts : list (option nat)) (retired : option nat) :=
  (pool_cache_activity mounts retired, pool_cache_activity mounts (Some 0)).

Theorem missing_retirement_preserves_complete_live_gauge mounts :
  unavailable_mounts mounts = 0 ->
  exists live, read_cache_coverage mounts None = (None, Some live).
Proof.
  intros Complete.
  assert (Life : pool_cache_activity mounts None = None).
  { destruct (pool_cache_activity mounts None) eqn:E; [|reflexivity].
    assert (Known : pool_cache_activity mounts None <> None) by congruence.
    apply pool_total_requires_complete_cache_sampling in Known. tauto. }
  assert (Live : pool_cache_activity mounts (Some 0) <> None).
  { apply pool_total_requires_complete_cache_sampling. split; congruence. }
  unfold read_cache_coverage. rewrite Life.
  destruct (pool_cache_activity mounts (Some 0)); [eauto | contradiction].
Qed.

Print Assumptions missing_retirement_preserves_complete_live_gauge.

(* The compatible GETATTR projection still needs both observations. Its
   separate residency field reports the complete live sample alone. *)
Definition getattr_status_coverage (mounts : list (option nat)) (retired : option nat) :=
  let (activity, residency) := read_cache_coverage mounts retired in
  (match activity, residency with
   | Some total, Some live => Some (total, live)
   | _, _ => None
   end, residency).

Theorem getattr_gauge_survives_missing_retirement mounts :
  unavailable_mounts mounts = 0 ->
  exists live, getattr_status_coverage mounts None = (None, Some live).
Proof.
  intros Complete.
  destruct (missing_retirement_preserves_complete_live_gauge mounts Complete) as [live Result].
  exists live. unfold getattr_status_coverage. now rewrite Result.
Qed.

Print Assumptions getattr_gauge_survives_missing_retirement.

(* After a missing live sample, later locks contribute only coverage.
   Replace each successful observation in that suffix with a marker. *)
Definition coverage_only (mounts : list (option nat)) : list (option nat) :=
  map (option_map (fun _ => 0)) mounts.

Theorem coverage_only_preserves_mount_counts mounts :
  sampled_mounts (coverage_only mounts) = sampled_mounts mounts /\
  unavailable_mounts (coverage_only mounts) = unavailable_mounts mounts.
Proof.
  induction mounts as [|[sample|] rest IH]; simpl; [auto| |];
    destruct IH as [Sampled Unavailable]; now rewrite Sampled, Unavailable.
Qed.

Theorem coverage_only_after_failure_keeps_total_unavailable mounts retired :
  pool_cache_activity (None :: coverage_only mounts) retired =
  pool_cache_activity (None :: mounts) retired.
Proof. reflexivity. Qed.

Print Assumptions coverage_only_preserves_mount_counts.
Print Assumptions coverage_only_after_failure_keeps_total_unavailable.

(* Watching keeps one selected Pool and one import. A refused response or
   a missing identity cannot establish or extend the stream. *)
Definition watch_sample (selected_pool : nat) (pinned : option nat)
    (reply : option (nat * nat)) : option nat :=
  match reply with
  | Some (pool, import_id) =>
      if Nat.eqb pool selected_pool then
        match pinned with
        | Some first => if Nat.eqb first import_id then pinned else None
        | None => Some import_id
        end
      else None
  | None => None
  end.

Theorem watch_refusal_yields_no_sample pool pinned :
  watch_sample pool pinned None = None.
Proof. reflexivity. Qed.

Theorem watch_first_sample_pins_live_import pool import_id :
  watch_sample pool None (Some (pool, import_id)) = Some import_id.
Proof. simpl. now rewrite Nat.eqb_refl. Qed.

Theorem watch_emission_preserves_pool_and_import selected first pool import_id next :
  watch_sample selected (Some first) (Some (pool, import_id)) = Some next ->
  pool = selected /\ import_id = first /\ next = first.
Proof.
  simpl. destruct (Nat.eqb pool selected) eqn:Pool; [|discriminate].
  destruct (Nat.eqb first import_id) eqn:Import; [|discriminate].
  intro Next. injection Next as Next.
  apply Nat.eqb_eq in Pool, Import. repeat split; congruence.
Qed.

Print Assumptions watch_refusal_yields_no_sample.
Print Assumptions watch_first_sample_pins_live_import.
Print Assumptions watch_emission_preserves_pool_and_import.

(* The owner captures this decision from its governor before it serves
   status. Neither a later slot release nor a missing table sample is
   an import transition. *)
Inductive HostCacheDecision :=
| HostNotConfigured | HostReserved
| HostPolicyDisabled | HostSlotsBusy | HostPolicyError.

Record ServingCacheImport := {
  serving_import_id : nat;
  serving_admission : HostCacheDecision
}.

Definition activity_observation {A : Type} (owner : ServingCacheImport)
    (_current_slots : nat) (sample : option A) :=
  (serving_import_id owner, serving_admission owner, sample).

Theorem activity_admission_survives_slot_release_and_sampling_loss
    (A : Type) owner slots next_slots (sample : A) :
  let '(id, decision, _) := activity_observation owner slots (Some sample) in
  activity_observation owner next_slots (None : option A) = (id, decision, None).
Proof. reflexivity. Qed.

Theorem watch_rejects_successor_admission selected old successor :
  serving_import_id old <> serving_import_id successor ->
  watch_sample selected (Some (serving_import_id old))
    (Some (selected, serving_import_id successor)) = None.
Proof.
  intro Different. simpl. rewrite Nat.eqb_refl.
  destruct (Nat.eqb (serving_import_id old) (serving_import_id successor)) eqn:Same;
    [apply Nat.eqb_eq in Same; contradiction | reflexivity].
Qed.

Print Assumptions activity_admission_survives_slot_release_and_sampling_loss.
Print Assumptions watch_rejects_successor_admission.
