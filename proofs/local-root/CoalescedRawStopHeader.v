(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* One exclusive raw batch finish at its exact frontier. The verifier
   reads the member, never the staging buffer. It can refuse even if the
   write completed. An empty attempt (including a retry after the staging
   buffer was cleared) still needs the ordinary write and verification. *)
Definition legacy_writes (staged : bool) := if staged then 2 else 1.
Definition coalesced_writes (staged exact : bool) :=
  if staged && negb exact then 2 else 1.
Definition tail_finish (staged write_ok exact rewrite_ok read_zero : bool) :=
  (negb staged || write_ok) && ((staged && exact) || rewrite_ok) && read_zero.
Definition finish (tail_ok sync_ok records_ok : bool) :=
  tail_ok && sync_ok && records_ok.

Theorem complete_exact_batch_uses_one_write s f r :
  coalesced_writes true true = 1 /\
  finish (tail_finish true s true true f) r true =
  finish (tail_finish true s false true f) r true.
Proof. reflexivity || (split; reflexivity). Qed.

Theorem failed_batch_write_or_verification_refuses exact retry sync records :
  finish (tail_finish true false exact retry true) sync records = false /\
  finish (tail_finish true true exact retry false) sync records = false.
Proof. destruct exact, retry; reflexivity || (split; reflexivity). Qed.

Theorem empty_batch_or_retry_still_writes exact rewrite_ok read_zero :
  legacy_writes false = coalesced_writes false exact /\
  tail_finish false true exact rewrite_ok read_zero = rewrite_ok && read_zero.
Proof. split; reflexivity. Qed.

Theorem no_sync_or_no_strict_readback_no_ack tail :
  finish tail false true = false /\ finish tail true false = false.
Proof. destruct tail; split; reflexivity. Qed.
