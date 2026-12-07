(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat Lia.
Require Import HandleSerial.
Import ListNotations.
(* reserve only checks that a handle could be issued. prepare may fail (for
   example on duplicate create or failed truncate); only install issues it. *)
Definition sequence {X Y Z:Type} (reserve:Y->X) (prepare:Z->Y) (install:Z) := reserve (prepare install).
Section Open.
Context {File:Type}.
Variables limit bound last:nat.
Variables active issued:list (File*nat).
Record outcome := Out { attempted:bool; number:nat; table:list (File*nat); history:list (File*nat) }.
Definition unchanged tried := Out tried last active issued.
Definition run (opened:option File) := sequence
 (fun next=>match select limit bound (length active) last with None=>unchanged false | Some h=>next h end)
 (fun next h=>match opened with None=>unchanged true | Some f=>next h f end)
 (fun h f=>Out true h ((f,h)::active) ((f,h)::issued)).
Theorem no_room_no_prepare opened: select limit bound (length active) last=None -> run opened=unchanged false.
Proof. unfold run,sequence; intros ->; reflexivity. Qed.
Theorem failed_prepare_no_issue h: select limit bound (length active) last=Some h -> run None=unchanged true.
Proof. unfold run,sequence; intros ->; reflexivity. Qed.
Theorem success_installs_once h f: select limit bound (length active) last=Some h ->
 run (Some f)=Out true h ((f,h)::active) ((f,h)::issued).
Proof. unfold run,sequence; intros ->; reflexivity. Qed.
Theorem preserves_session opened: session limit bound last active issued ->
 session limit bound (number (run opened)) (table (run opened)) (history (run opened)).
Proof. intros H. unfold run,sequence; destruct (select _ _ _ _) as [h|] eqn:E; [destruct opened|]; simpl; auto; econstructor 2;eauto. Qed.
End Open.
