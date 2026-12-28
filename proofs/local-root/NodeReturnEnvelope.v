(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool Arith Lia.

(* The provider grants a set of exclusive units with its last endpoint.
   Owner and provider hold the SAME open descriptions. Count the union
   rather than the two references, including after a provider restart. *)
Definition paid (owner service : bool) (units : nat) :=
  if orb owner service then units else 0.
Theorem owner_keeps_return units old : paid true old units = units.
Proof. reflexivity. Qed.
Theorem worker_keeps_request units old : paid old true units = units.
Proof. destruct old; reflexivity. Qed.
Theorem no_split_release units owner service : 0 < units -> paid owner service units = 0 ->
  owner = false /\ service = false.
Proof.
  destruct owner, service; intros positive zero; unfold paid in zero; cbn in zero.
  all: try solve [split; reflexivity].
  all: rewrite zero in positive; exact (False_rect _ (Nat.lt_irrefl 0 positive)).
Qed.

(* MiB. Fixed maintenance, optional CPU, wide pair and bounded fragmented
   scratch. Per-width allowances cover parked inputs, results and ports. *)
Definition worst (w : nat) := 64 + 12 * w.
Definition units (w : nat) := if w <=? 5 then 2 else 3.
Theorem terminal_fits w : 1 <= w <= 8 -> worst w <= 64 * units w /\ units w <= 3.
Proof.
  unfold worst, units. destruct (w <=? 5) eqn:E; [apply Nat.leb_le in E | apply Nat.leb_gt in E]; lia.
Qed.
Theorem aggregate old width cap : 1 <= width <= 8 -> old + units width <= cap ->
  64 * old + worst width <= 64 * cap.
Proof. intros H W. destruct (terminal_fits width H) as [Hfit _]. lia. Qed.
Print Assumptions owner_keeps_return.
Print Assumptions worker_keeps_request.
Print Assumptions no_split_release.
Print Assumptions terminal_fits.
Print Assumptions aggregate.
