(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia List.
Import ListNotations.

Inductive units := Raw | Binary | Decimal.

(* The left-to-right command line includes arguments inserted by a shell alias. *)
Definition choose (flags : list units) := last flags Binary.

Theorem no_flag_is_binary : choose [] = Binary.
Proof. reflexivity. Qed.

Theorem last_explicit_flag_wins : forall before requested,
  choose (before ++ [requested]) = requested.
Proof. intros before requested; induction before as [|u prior IH]; simpl; auto.
  destruct prior as [|p tail]; simpl in *; auto.
Qed.

Inductive display := Exact (n : nat) | Scaled (base bytes : nat).
Definition render (machine : bool) (style : units) (n : nat) : display :=
  if machine then Exact n else
  match style with
  | Raw => Exact n
  | Binary => Scaled 1024 n
  | Decimal => Scaled 1000 n
  end.

Theorem raw_and_machine_are_exact : forall flags n,
  render true (choose flags) n = Exact n /\ render false Raw n = Exact n.
Proof. auto. Qed.

(* At any chosen suffix, ties round up using an integer half-step. *)
Definition tenths (bytes scale : nat) := (10 * bytes + scale / 2) / scale.

Theorem rounding_interval : forall bytes scale,
  0 < scale ->
  scale * tenths bytes scale <= 10 * bytes + scale / 2 <
  scale * S (tenths bytes scale).
Proof.
  intros bytes scale Hscale; unfold tenths.
  pose proof (Nat.div_mod (10 * bytes + scale / 2) scale ltac:(lia)) as Eq.
  pose proof (Nat.mod_upper_bound (10 * bytes + scale / 2) scale ltac:(lia)) as Bound.
  rewrite Nat.mul_succ_r; lia.
Qed.
