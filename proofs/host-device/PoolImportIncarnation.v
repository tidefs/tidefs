(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Arith.PeanoNat Bool.Bool.

(* The PID is the lookup key. Compare starts only within the record's
   boot, PID namespace and time namespace, with an authoritative procfs
   view. No observation error is evidence of death. A tick collision is
   conservative: the record remains busy. *)
Inductive Observation := Unverified | Absent | AtStart (ticks : nat).
Definition stale (same_scope : bool) (start : nat) (seen : Observation) : bool :=
  same_scope && match seen with
                | Unverified => false
                | Absent => true
                | AtStart ticks => negb (start =? ticks)
                end.

Theorem same_process_is_not_stale scope start :
  stale scope start (AtStart start) = false.
Proof. unfold stale; now rewrite Nat.eqb_refl, andb_false_r. Qed.

Theorem unverified_scope_or_process_is_not_stale start seen :
  stale false start seen = false /\ stale true start Unverified = false.
Proof. split; reflexivity. Qed.

Theorem same_pid_with_different_start_is_stale start next :
  start <> next -> stale true start (AtStart next) = true.
Proof. intro H. simpl. now apply negb_true_iff, Nat.eqb_neq. Qed.

(* A carrier predecessor is checked against the current record under import
   exclusion. Disk matching is independent (PoolUblkRecovery.v). The exact
   predecessor's provider must release its separate I/O custody as well. *)
Definition takeover (dead carrier exact_claim provider_idle : bool) : bool :=
  dead && (negb carrier || exact_claim) && provider_idle.

Theorem takeover_preserves_provider_and_carrier dead carrier exact idle :
  takeover dead carrier exact idle = true ->
  dead = true /\ idle = true /\ (carrier = true -> exact = true).
Proof. destruct dead, carrier, exact, idle; simpl; intuition discriminate. Qed.

Print Assumptions same_process_is_not_stale.
Print Assumptions unverified_scope_or_process_is_not_stale.
Print Assumptions same_pid_with_different_start_is_stale.
Print Assumptions takeover_preserves_provider_and_carrier.

(* The PID in GET_DEV_INFO2 is diagnostic. In particular it can name a
   different process while the old queue remains quiesced. This projection
   assumes Linux START_USER_RECOVERY refuses a live or retained queue fd;
   the pinned disk, import claim and provider custody are separately checked. *)
Definition recover_queue
    (exact_disk quiesced released : bool) (_reported_pid : option nat) : bool :=
  exact_disk && quiesced && released.

Theorem no_recovery_without_released_exact_queue disk quiesced released pid :
  recover_queue disk quiesced released pid = true ->
  disk = true /\ quiesced = true /\ released = true.
Proof. unfold recover_queue. rewrite !andb_true_iff. intuition. Qed.

Theorem recycled_pid_does_not_decide_queue_recovery pid :
  recover_queue true true true (Some pid) = recover_queue true true true None.
Proof. reflexivity. Qed.

Print Assumptions no_recovery_without_released_exact_queue.
Print Assumptions recycled_pid_does_not_decide_queue_recovery.
