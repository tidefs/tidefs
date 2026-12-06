(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Import ListNotations.
(* One fenced, exclusive owner; an unsuccessful file operation leaves the
   old extent intact. The proof does not cover crashes between the steps. *)
Inductive op := ApplyFile | PublishGeometry.
Definition program := [ApplyFile;PublishGeometry].
Inductive progress := Prepared | Applied | Committed.
Definition advance p op ok := match p,op with
 | Prepared,ApplyFile=>if ok:bool then Some Applied else None
 | Applied,PublishGeometry=>Some Committed | _,_=>None end.
Fixpoint run p ops ok := match ops with []=>p | op::tl=>
 match advance p op ok with Some next=>run next tl ok|None=>p end end.
Definition file_changed p := match p with Prepared=>false|_=>true end.
Definition published p := match p with Committed=>true|_=>false end.
Definition commit valid ok := if valid:bool then run Prepared program ok else Prepared.
Theorem publish_iff valid ok : published (commit valid ok)=andb valid ok.
Proof. destruct valid,ok;reflexivity. Qed.
Theorem final_agreement valid ok : file_changed (commit valid ok)=published (commit valid ok).
Proof. destruct valid,ok;reflexivity. Qed.
Theorem failure_preserves valid ok : andb valid ok=false -> commit valid ok=Prepared.
Proof. destruct valid,ok;simpl;congruence. Qed.
Theorem no_early_publication ok : published (run Prepared [ApplyFile] ok)=false.
Proof. destruct ok;reflexivity. Qed.
Theorem retry_after_failure : run (commit true false) program true=Committed.
Proof. reflexivity. Qed.
