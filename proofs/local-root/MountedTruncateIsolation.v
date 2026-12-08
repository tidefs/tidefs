(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Require Import MountedAcknowledgedPrefix.
Import ListNotations.
Section Truncate.
Context {operation : Type}.
Variable truncate : operation.

(* The incoming truncate has not started while draining the acknowledged
   prefix. A verified drain may make it durable even if the new truncate
   is later refused; a failed/uncertain drain cannot enroll the request. *)
Definition isolate (o : @Owner operation) drain request : @Owner operation :=
  match drain with
  | RefusedBeforeSelection | UncertainSelection => finish o [] drain
  | VerifiedSelection => finish (finish o [] VerifiedSelection) [truncate] request
  end.

Theorem no_truncate_after_failed_drain o request :
  isolate o RefusedBeforeSelection request = o /\
  fenced (isolate o UncertainSelection request) = true.
Proof. split; reflexivity. Qed.

Theorem isolated_refusal_keeps_acknowledged_prefix o :
  visible (isolate o VerifiedSelection RefusedBeforeSelection) = visible o /\
  stable (isolate o VerifiedSelection RefusedBeforeSelection) = visible o /\
  pending (isolate o VerifiedSelection RefusedBeforeSelection) = [].
Proof. unfold isolate, finish. repeat split; unfold visible; simpl; repeat rewrite app_nil_r; reflexivity. Qed.

Theorem only_verified_success_publishes_truncate o :
  stable (isolate o VerifiedSelection VerifiedSelection) = visible o ++ [truncate] /\
  pending (isolate o VerifiedSelection VerifiedSelection) = [] /\
  fenced (isolate o VerifiedSelection UncertainSelection) = true.
Proof. unfold isolate, finish. repeat split; unfold visible; simpl; repeat rewrite app_nil_r; reflexivity. Qed.
End Truncate.
