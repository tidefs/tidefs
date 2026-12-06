(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List NArith Bool.
Require Import SparseWrite CarryWrite.
Import ListNotations.
(* A dedicated zero write preserves verified mappings. An already absent
   chunk stays a hole. Ordinary sparse writes and discard keep their rule. *)
Definition retain_with {A}(either both:A->A->A)(nonzero zero_write present:A) :=
 either nonzero (both zero_write present).
Definition retain := retain_with orb andb.
Theorem ordinary_exact nz present : retain nz false present=nz.
Proof. destruct nz;reflexivity. Qed.
Theorem zero_mapping present : retain false true present=present.
Proof. reflexivity. Qed.
Theorem zero_present_exact prefix before suffix : let zeros:=repeat 0%N (length before) in
 let old:=prefix++before++suffix in let new:=prefix++zeros++suffix in
 let c := choose (retain (stored new) true true) (bytes_eq before zeros) in
 mapped c=true /\ result (length new) old new c=new /\ needs_data c=negb (bytes_eq before zeros).
Proof. cbn zeta. unfold retain,retain_with;rewrite orb_true_r.
 destruct (bytes_eq before _) eqn:E;cbn [choose mapped result needs_data];split;auto.
 apply bytes_eq_exact in E;now rewrite <-E. Qed.
Theorem zero_hole_exact width : let c:=choose (retain false true false) true in
 mapped c=false /\ needs_data c=false /\ result width [] [] c=repeat 0%N width.
Proof. repeat split. Qed.
From Stdlib Require Import Strings.String.
Local Open Scope string_scope.
Definition render := retain_with (fun a b=>a++" || "++b) (fun a b=>"("++a++" && "++b++")")
 "nonzero" "zero_write" "present".
Redirect "zero-mapping" Eval vm_compute in render.
