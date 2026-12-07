(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool Lists.List.
Import ListNotations.

(* Media walks refine the listed checks within each retained root. This rule
   does not choose the root, provide backing-file custody or prove I/O. *)
Section Admission.
Context {Root Digest Dataset:Type}.
Variable digest : Root -> Digest.
Variable equal : Digest -> Digest -> bool.
Hypothesis equal_exact : forall a b, equal a b = true <-> a = b.
Variable graph : Root -> bool.
Variable present : Root -> Dataset -> bool.

Definition admit roots expected selected :=
  match hd_error (rev roots) with
  | None => false
  | Some tip => forallb graph roots && equal (digest tip) expected && present tip selected
  end.

Theorem native_graph_exact roots expected selected :
  admit roots expected selected = true <->
  exists tip, hd_error (rev roots) = Some tip /\
    (forall r, In r roots -> graph r = true) /\
    digest tip = expected /\ present tip selected = true.
Proof.
  unfold admit. destruct (hd_error (rev roots)) as [t|].
  - rewrite !andb_true_iff, forallb_forall, equal_exact; split.
    + intros [[A B] C]. exists t; auto.
    + intros (r & [= <-] & A & B & C); auto.
  - split; [discriminate|intros (? & ? & _); discriminate].
Qed.

Theorem any_retained_failure_refuses roots expected selected r :
  In r roots -> graph r = false -> admit roots expected selected = false.
Proof.
  intros I G. destruct (admit roots expected selected) eqn:E; auto.
  apply native_graph_exact in E as (? & _ & S & _). rewrite (S r I) in G. discriminate.
Qed.
End Admission.

(* The launcher is a projection into the kernel request, not a second
   authority to recover a root, choose a source, or fall back to another mount. *)
Section Launcher.
Context {Path Identity Digest Dataset : Type}.
Record Target := {
  source : Path;
  identity : Identity;
  dataset : Dataset;
  expected_tip : Digest;
}.
Variable kernel_mount_ro : Target -> bool.
Definition direct_mount (parsed : option Target) :=
  match parsed with None => false | Some target => kernel_mount_ro target end.

Theorem direct_mount_exact parsed :
  direct_mount parsed = true <->
    exists target, parsed = Some target /\ kernel_mount_ro target = true.
Proof.
  destruct parsed as [target|]; simpl.
  - split; [intros H; now exists target|now intros (? & [= <-] & H)].
  - split; [discriminate|intros (? & H & _); discriminate].
Qed.

Theorem direct_mount_refusal_stays_refused target :
  kernel_mount_ro target = false -> direct_mount (Some target) = false.
Proof. exact (fun H => H). Qed.
End Launcher.
