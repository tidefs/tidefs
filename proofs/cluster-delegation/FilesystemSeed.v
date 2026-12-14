(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.

(* The recovered flat namespace is sorted by name and inode respectively.
   A hard link adds a name row, not another inode or another copy of bytes.
   Physical references and generations do not enter the logical transcript. *)
Record file := File { inode : nat; data : list nat; placement : nat }.
Record member := Member {
  pool : nat; dataset : nat; names : list (list nat * nat);
  files : list file; physical_root : nat
}.
Definition transcript m :=
  (pool m, dataset m, names m, map (fun f => (inode f, data f)) (files m)).
Definition inspect locked canonical verified complete m :=
  if locked && canonical && verified && complete then Some (transcript m) else None.

Theorem report_exact locked canonical verified complete m report :
  inspect locked canonical verified complete m = Some report <->
  locked = true /\ canonical = true /\ verified = true /\ complete = true /\
  transcript m = report.
Proof.
  unfold inspect. destruct locked, canonical, verified, complete;
    cbn [andb]; split.
  all: try solve [intros (_ & _ & _ & _ & <-); reflexivity].
  all: intros H; try discriminate.
  all: try (injection H as <-; repeat split; reflexivity).
  all: intuition discriminate.
Qed.

Definition rehouse m root relocate :=
  Member (pool m) (dataset m) (names m)
    (map (fun f => File (inode f) (data f) (relocate (placement f))) (files m)) root.
Theorem placement_independent m root relocate :
  transcript (rehouse m root relocate) = transcript m.
Proof. unfold transcript, rehouse; simpl. rewrite map_map. reflexivity. Qed.

Theorem equal_report_binds_namespace_and_bytes a b id :
  inspect true true true true a = Some id -> inspect true true true true b = Some id ->
  pool a = pool b /\ dataset a = dataset b /\ names a = names b /\
  map (fun f => (inode f, data f)) (files a) = map (fun f => (inode f, data f)) (files b).
Proof. simpl. unfold transcript. intros H G. injection H as H. injection G as G. rewrite <- H in G.
  now injection G. Qed.

(* The verified input is bound to the operator's expected seed. Destination
   geometry and blankness are checked under the same retained device claim.
   Payload reaches stable media and compares exactly before either label may
   be submitted. The primary is the last sector to publish. *)
Definition install_admitted source expected claimed geometry blank :=
  source && expected && claimed && geometry && blank.
Inductive install_cut := BeforeData | DataPartial | DataVerified | BackupStable | PrimarySubmitted | Complete.
Definition payload_verified cut :=
  match cut with BeforeData | DataPartial => false | _ => true end.
Definition labels_may_select cut primary_exact :=
  match cut with PrimarySubmitted | Complete => primary_exact | _ => false end.
Definition install_success cut durable readback :=
  match cut with Complete => durable && readback | _ => false end.

Theorem write_seed_requires_exclusive_blank_compatible_target source expected claimed geometry blank :
  install_admitted source expected claimed geometry blank = true ->
  source = true /\ expected = true /\ claimed = true /\ geometry = true /\ blank = true.
Proof. unfold install_admitted. repeat rewrite andb_true_iff. tauto. Qed.

Theorem selected_seed_never_exposes_unverified_payload cut primary_exact :
  labels_may_select cut primary_exact = true -> payload_verified cut = true.
Proof. destruct cut; simpl; intuition discriminate. Qed.

Theorem acknowledged_seed_has_durable_exact_readback cut durable readback :
  install_success cut durable readback = true ->
  cut = Complete /\ durable = true /\ readback = true.
Proof. destruct cut; simpl; try discriminate. rewrite andb_true_iff. tauto. Qed.

(* Receipt delivery cannot change a verified installation or authorize a new
   install on its now nonblank media. *)
Definition install_receipt cut durable readback delivered :=
  (cut, install_success cut durable readback && delivered).

Theorem filesystem_install_lost_receipt_keeps_complete_seed cut durable readback :
  install_success cut durable readback = true ->
  install_receipt cut durable readback false = (Complete, false) /\
  forall source expected claimed geometry,
    install_admitted source expected claimed geometry false = false.
Proof.
  intro H. unfold install_receipt. rewrite H. simpl.
  apply acknowledged_seed_has_durable_exact_readback in H as (-> & _).
  split; [reflexivity|]. intros. unfold install_admitted. now rewrite andb_false_r.
Qed.

Print Assumptions filesystem_install_lost_receipt_keeps_complete_seed.
