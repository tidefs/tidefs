(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Strings.String.
Require Import DatasetSelection.
Import ListNotations.
Section Admission.
Context {Id F V:Type} (live:Id->option(row F V)) (retired:Id->bool).
Definition open_view id := if retired id then ([],Refuse Missing) else mount View (option_map for_volume (live id)).
Theorem exact_reader id v : open_view id=([ExposeReader],Allow v) <-> retired id=false /\ live id=Some(Volume v).
Proof. unfold open_view;destruct (retired id),(live id) as [[[] a|b]|];cbn;intuition congruence. Qed.
End Admission.
(* Pure read gate after pinning the verified tip, complete catalog bytes and
   decoded volume map. A hole still depends on both metadata observations. *)
Definition gate_with {A} (both:A->A->A) catalog map := both catalog map.
Inductive answer := Error | Hole | Data.
Definition read (tip catalog map mapped data:bool) :=
 if tip && gate_with andb catalog map then if mapped then if data then Data else Error else Hole else Error.
Theorem hole_exact t c m d ok : read t c m d ok=Hole <-> t=true /\ c=true /\ m=true /\ d=false.
Proof. destruct t,c,m,d,ok;cbn;intuition congruence. Qed.
Theorem data_exact t c m d ok : read t c m d ok=Data <-> t=true /\ c=true /\ m=true /\ d=true /\ ok=true.
Proof. destruct t,c,m,d,ok;cbn;intuition congruence. Qed.
(* Acquisition is not acceptance. Use a combined observation only after
   checking its catalog and manifest sectors independently. Otherwise run
   the original exact reads; partial observations do not reach the gate. *)
Definition paired (complete catalog_auth manifest_auth : bool) (grouped exact : bool * bool) :=
  if complete && catalog_auth && manifest_auth then grouped else exact.
Theorem paired_equivalent complete ca ma grouped exact :
  (complete && ca && ma = true -> grouped = exact) ->
  paired complete ca ma grouped exact = exact.
Proof. unfold paired. destruct (complete && ca && ma); auto. Qed.
Theorem paired_binding_keeps_both_checks complete ca ma grouped exact :
  gate_with andb (fst (paired complete ca ma grouped exact)) (snd (paired complete ca ma grouped exact)) = true ->
  if complete && ca && ma then fst grouped = true /\ snd grouped = true
  else fst exact = true /\ snd exact = true.
Proof. unfold paired,gate_with. destruct (complete && ca && ma); apply andb_true_iff. Qed.
Local Open Scope string_scope.
Definition code:=gate_with (fun a b=>a++" && "++b) "catalog_matches" "v.verify_map(reader, offset, end, manifest)?".
Set Printing Width 1000.
Redirect "volume-read-binding" Eval vm_compute in code.
