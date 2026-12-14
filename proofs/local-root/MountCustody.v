(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Require Import InspectedDataset DatasetSelection.
Import ListNotations.
Section Custody.
Context {Digest Id F V:Type} (same:Digest->Digest->bool).
Hypothesis equality : forall d e, same d e=true <-> d=e.
(* Abstract the state reported by shared/exclusive member locking. The caller
   supplies one verified root and catalog from inside the acquired lock. *)
Inductive holding := Available | Readers | Writer.
Definition compatible h m := match h,m with
 | Available,_ | Readers,View => true | _,_ => false end.
Definition attempt h m floor digest (v:option (@view Digest Id F V)) id :=
 if compatible h m then inspected same floor (Some digest) v
    (fun c=>mount m (option_map for_filesystem (c id))) else None.
Theorem host_admits_exact h m floor digest v id obj :
 attempt h m floor digest v id = Some ([match m with View=>ExposeReader | Edit=>StartTakeover end],Allow obj) <->
 compatible h m=true /\ exists g c, v=Some((g,digest),c) /\ floor<=g /\ c id=Some(Filesystem false obj).
Proof. unfold attempt;destruct (compatible h m);[|split;[discriminate|intros [H _];discriminate]].
 rewrite (mount_exact same equality). split.
 - intros (g & d & c & R & G & [H|H] & Fv);[discriminate|injection H as <-]. eauto 8.
 - intros (_ & g & c & R & G & Fv);eauto 9. Qed.
Theorem reader_excludes_writer m floor digest v id :
 attempt Readers Edit floor digest v id=None /\ attempt Writer m floor digest v id=None.
Proof. destruct m;split;reflexivity. Qed.
Theorem stale_after_release m floor d old g (c:@catalog Id F V) id : old<>d ->
 attempt Available m floor old (Some((g,d),c)) id=None.
Proof. intros H;cbn [attempt compatible inspected]. destruct (ExpectedRoot.admit _ _ _ _) eqn:E;auto.
 apply (ExpectedRoot.admits_only_selected same equality) in E as (? & ? & [= <- <-] & _ & [DW|DW]);congruence. Qed.
(* FUSE device presence is an observation, not a reservation. Reject before
   entering member custody; a later session start is outside this model. *)
Definition fuse_attempt (device:bool) h m floor digest v id :=
 if device then attempt h m floor digest v id else None.
Theorem missing_fuse_no_action h m floor digest v id :
 fuse_attempt false h m floor digest v id=None.
Proof. reflexivity. Qed.
Theorem fuse_admits_exact device h m floor digest v id obj :
 fuse_attempt device h m floor digest v id =
 Some ([match m with View=>ExposeReader | Edit=>StartTakeover end],Allow obj) <->
 device=true /\ compatible h m=true /\ exists g c, v=Some((g,digest),c) /\
 floor<=g /\ c id=Some(Filesystem false obj).
Proof. destruct device;cbn [fuse_attempt].
 - rewrite host_admits_exact;tauto.
 - split;[discriminate|intros [H _];discriminate]. Qed.
End Custody.

(* Headless import runs while holding a provisional member claim. The raw
   receipt verifier supplies the exact selected root, or no root on error.
   Ordinary native mount and headless import use the same root decoder;
   a directory-backed root has no native custody. A prepared filesystem
   transition still owes the existing exact-successor check. *)
Module NativeOwner.
Inductive root_shape := Ordinary | DirectoryPack.
Inductive claim := Available | Native.

Definition admit (selected : option root_shape) (rest_valid : bool) :=
  match selected, rest_valid with
  | Some Ordinary, true => Native
  | _, _ => Available
  end.

Theorem native_claim_requires_supported_selected_root selected rest_valid :
  admit selected rest_valid = Native <->
  selected = Some Ordinary /\ rest_valid = true.
Proof. destruct selected as [[]|], rest_valid; simpl; intuition congruence. Qed.

Theorem selected_pack_leaves_member_unclaimed rest_valid :
  admit (Some DirectoryPack) rest_valid = Available.
Proof. destruct rest_valid; reflexivity. Qed.
End NativeOwner.

(* The foreground CLI can print progress as soon as the import claim is
   acquired. This happens before the owner startup result is available. *)
Module ForegroundImportReport.
Inductive progress := ImportClaimAcquired | OwnerReady.

Inductive startup_plan := PrepareMount | PrepareUnmountedOwner.

Definition startup_report (mount : bool) :=
  if mount then PrepareMount else PrepareUnmountedOwner.

Theorem headless_startup_reports_no_mount :
  startup_report false = PrepareUnmountedOwner.
Proof. reflexivity. Qed.

Print Assumptions headless_startup_reports_no_mount.

Definition claim_progress (claim_acquired : bool) : option progress :=
  if claim_acquired then Some ImportClaimAcquired else None.

Theorem claim_report_requires_custody claim_acquired :
  claim_progress claim_acquired = Some ImportClaimAcquired <->
  claim_acquired = true.
Proof. destruct claim_acquired; simpl; intuition discriminate. Qed.

Theorem claim_report_does_not_assert_readiness claim_acquired :
  claim_progress claim_acquired <> Some OwnerReady.
Proof. destruct claim_acquired; discriminate. Qed.

Print Assumptions claim_report_requires_custody.
Print Assumptions claim_report_does_not_assert_readiness.
End ForegroundImportReport.
