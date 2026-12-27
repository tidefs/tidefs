(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* Expiry is separate from collecting a live read. A matched status is
   custody evidence, not permission to hand out a record or send a mate.
   A settled syscall error still returns custody, but is not a retry. *)
Inductive phase := Unposted | Joiner | PrimaryWithMate | InFlight | Projection.
Inductive status := Returned | Failed | Missing | Invalid.
Inductive peer_outcome := NoChange | Retry | IoError.
Record outcome := result { release_pin : bool; fence : bool;
  peers : peer_outcome; post : bool; deliver : bool }.

Definition expiry (p : phase) (s : status) : outcome :=
  match p, s with
  | Unposted, _ | Joiner, _ => result false false NoChange false false
  | Projection, Returned | Projection, Failed => result true false NoChange false false
  | Projection, Missing | Projection, Invalid => result false true NoChange false false
  | (PrimaryWithMate | InFlight), Returned => result true false Retry false false
  | (PrimaryWithMate | InFlight), Failed => result true false IoError false false
  | (PrimaryWithMate | InFlight), (Missing | Invalid) => result false true IoError false false
  end.

Theorem expired_read_never_posts_or_delivers p s :
  post (expiry p s) = false /\ deliver (expiry p s) = false.
Proof. destruct p, s; split; reflexivity. Qed.

Theorem primary_terminal_returns_custody_without_a_mate :
  expiry PrimaryWithMate Returned = result true false Retry false false.
Proof. reflexivity. Qed.

Theorem unknown_physical_custody_fences p s :
  (p = PrimaryWithMate \/ p = InFlight \/ p = Projection) ->
  (s = Missing \/ s = Invalid) -> fence (expiry p s) = true /\ release_pin (expiry p s) = false.
Proof. intros [-> | [-> | ->]] [-> | ->]; split; reflexivity. Qed.

Theorem joining_expiry_does_not_settle_the_shared_flight s :
  peers (expiry Joiner s) = NoChange.
Proof. destruct s; reflexivity. Qed.

Theorem terminal_failure_is_not_shared_retry : peers (expiry InFlight Failed) = IoError.
Proof. reflexivity. Qed.

Print Assumptions expired_read_never_posts_or_delivers.
Print Assumptions primary_terminal_returns_custody_without_a_mate.
Print Assumptions unknown_physical_custody_fences.
Print Assumptions joining_expiry_does_not_settle_the_shared_flight.
Print Assumptions terminal_failure_is_not_shared_retry.
