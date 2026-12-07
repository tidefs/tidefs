(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool NArith.
Require Import DeviceReceipt.
Import ListNotations.
Local Open Scope N_scope.
(* The private server mints the receipt. Its callback holds the checked file
   through every job. No independent device name is an input to the plan. *)
Definition allowed isolated r b a boot_now fd := isolated && accept r b a boot_now fd.
Theorem own_handle isolated r b a os fd : allowed isolated r b a os fd = true ->
 isolated = true /\ owns (issued r) b = true /\ owns (issued r) a = true /\
 boot (issued r) = os /\ seq (issued r) <> 0 /\ seq (issued r) = fd.
Proof. unfold allowed; rewrite andb_true_iff, opened_exact; trivial. Qed.
Inductive job := SeqWrite | SeqRead | RandWrite | RandRead | Trim.
Definition jobs := [SeqWrite; SeqRead; RandWrite; RandRead; Trim].
Definition bytes j := match j with Trim => 2097152 | _ => 3145728 end.
(* fio's successful receipt and the matching direction of kernel diskstats
   are independent observations. Extra reads during write verification are OK. *)
Definition valid j os_ok reported before after := os_ok && (reported =? bytes j) &&
 ((before + bytes j / 512) <=? after).
Theorem transferred j ok reported before after : valid j ok reported before after = true <->
 ok = true /\ reported = bytes j /\ before + bytes j / 512 <= after.
Proof. unfold valid;rewrite !andb_true_iff,N.eqb_eq,N.leb_le;tauto. Qed.
Definition complete authorized (evidence : job -> bool) closed := authorized && forallb evidence jobs && closed.
Theorem complete_exact auth evidence closed : complete auth evidence closed = true <->
 auth = true /\ (forall j, evidence j = true) /\ closed = true.
Proof. unfold complete;rewrite !andb_true_iff,forallb_forall;split.
 - intros [[A H] C];repeat split;auto;intro j;apply H;destruct j;cbn;tauto.
 - intros [A [H C]];repeat split;auto.
Qed.
