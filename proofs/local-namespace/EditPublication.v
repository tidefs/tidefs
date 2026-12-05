(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat Lia.
Require Import RootPublication WriterSchedule EditReserve.
Import ListNotations.

(* The final continuation stages the filesystem manifest, then the catalog and
   allocator and only then enters the member's existing root-label writer. *)
Inductive table_step := NameTable | InodeTable.
Definition tables (birth:bool) := (if birth then [NameTable] else []) ++ [InodeTable].
Definition role s := match s with NameTable=>Names | InodeTable=>Inodes end.
Lemma publication_metadata birth : map role (tables birth) ++ [Manifest;Catalog;Allocator] = metadata birth.
Proof. destruct birth; reflexivity. Qed.
Lemma rotation_upper d t : highest (publish d (S (highest d)) t) <= S (highest d).
Proof.
  set (g:=S (highest d)). assert (B: forall p c, generation (publish d g t p c)<=g).
  { intros p c; pose proof (copy_le_highest d p c). unfold publish,replace.
    destruct (Bool.eqb_spec p (Nat.odd g)) as [->|N]; [|unfold g; lia].
    destruct t as [[]|[]|],c; cbn [persist generation]; unfold g in *; lia. }
  unfold highest at 1; unfold highest_pair. specialize (B false Primary) as A; specialize (B false Backup) as C;
  specialize (B true Primary) as E; specialize (B true Backup) as F; lia.
Qed.
Theorem selected_file_generations d t po bo r : mirrored d (highest d) ->
  let img:=image d (S (highest d)) (stopped publication t) po bo in select img=Some r ->
  (r=highest d \/ r=S (highest d)) /\ (t=Delivered -> r=S (highest d)).
Proof.
  intros Ready img Sel. unfold img in Sel. destruct (writer_cut_refines d (S (highest d)) t po bo) as [Media _].
  rewrite (select_extensional _ _ Media) in Sel; apply select_highest in Sel.
  set (tc:=observed_cut t (stopped publication t) po bo) in *.
  pose proof (rotation_upper d tc). pose proof (mirror_le_highest _ _ (rotate_keeps_tip d _ tc Ready)). split; [lia|].
  intros ->. unfold tc in Sel,H; cbn [observed_cut] in Sel,H. pose proof (mirror_le_highest _ _ (acknowledged_mirrors d (S (highest d)))); lia.
Qed.
(* Abstract authenticated placements to indices in a disjoint append suffix.
   A snapshot observes every frame it reaches, not just its root stamp. *)
Section Snapshots.
Context {A:Type}.
Definition walk (media:list A) refs := map (nth_error media) refs.
Lemma older_graph_unchanged old tail refs : Forall (fun n=>n<length old) refs ->
  walk (old++tail) refs=walk old refs.
Proof. intro H; induction H; cbn [walk map]; auto. rewrite nth_error_app1 by assumption. f_equal; auto. Qed.
Inductive cut_at := DuringAppend (suffix:list A) | DuringLabels (t:stop) (po bo:outcome).
Definition media_at old new cut := old ++ match cut with DuringAppend suffix=>suffix | DuringLabels _ _ _=>new end.
Definition labels_at d cut := match cut with DuringAppend _=>d | DuringLabels t po bo=>image d (S (highest d)) (stopped publication t) po bo end.
Theorem edit_cut_graph d old new oldrefs newrefs cut r : mirrored d (highest d) ->
  Forall (fun n=>n<length old) oldrefs -> select (labels_at d cut)=Some r ->
  (r=highest d /\ walk (media_at old new cut) oldrefs=walk old oldrefs) \/
  (r=S (highest d) /\ walk (media_at old new cut) newrefs=walk (old++new) newrefs).
Proof.
  intros Mir Refs Selected. destruct cut as [tail|t po bo]; cbn [labels_at media_at] in *.
  - left; split; [symmetry; now apply select_highest|now apply older_graph_unchanged].
  - destruct (proj1 (selected_file_generations _ _ _ _ _ Mir Selected)) as [E|E];
    [left; split; [assumption|now apply older_graph_unchanged]|right; auto].
Qed.
End Snapshots.
