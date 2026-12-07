(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith Lia.
Import ListNotations.

(* Queue admission only. A 4 KiB segment here is a physical segment in the
   advertised geometry, not an io_uring buffer, a BIO, or a root transaction. *)
Record limits := Limits {
  request_sectors : nat;
  segment_sectors : nat;
  segment_boundary : nat;
  discard_sectors : nat;
  zero_sectors : nat;
  segments : nat;
}.
Inductive start := FreshFixed | FreshOther | Reconnect.
Definition choose how old :=
  match how with
  | FreshFixed => Limits (request_sectors old) (segment_sectors old)
      (segment_boundary old) (discard_sectors old) (zero_sectors old)
      (request_sectors old / 8)
  | _ => old
  end.
Fixpoint total_sectors (parts : list nat) : nat :=
  match parts with [] => 0 | x :: rest => x + total_sectors rest end.
Definition admitted lim parts :=
  Forall (fun n => 8 <= n /\ n <= segment_sectors lim) parts /\
  total_sectors parts <= request_sectors lim /\ length parts <= segments lim.

Theorem other_paths_unchanged old :
  choose FreshOther old = old /\ choose Reconnect old = old.
Proof. split; reflexivity. Qed.

Theorem fixed_transfer_geometry_unchanged old :
  let new := choose FreshFixed old in
  (request_sectors new, segment_sectors new, segment_boundary new,
   discard_sectors new, zero_sectors new) =
  (request_sectors old, segment_sectors old, segment_boundary old,
   discard_sectors old, zero_sectors old).
Proof. reflexivity. Qed.

Lemma segment_lower_bound parts : Forall (fun n => 8 <= n) parts ->
  8 * length parts <= total_sectors parts.
Proof. induction 1; cbn; lia. Qed.

Theorem fixed_never_admits_more_bytes old parts :
  admitted (choose FreshFixed old) parts -> total_sectors parts <= request_sectors old.
Proof. intros (_ & H & _); exact H. Qed.

Theorem fixed_segment_count_not_extra_cap old parts :
  Forall (fun n => 8 <= n /\ n <= segment_sectors old) parts ->
  total_sectors parts <= request_sectors old -> admitted (choose FreshFixed old) parts.
Proof.
  intros F B. repeat split; try assumption.
  assert (L : Forall (fun n => 8 <= n) parts).
  { eapply Forall_impl; [|exact F]. intros x [H _]; exact H. }
  pose proof (segment_lower_bound _ L) as O.
  cbn [choose segments]. apply Nat.div_le_lower_bound; lia.
Qed.

Example canonical_48k_admitted : admitted
  (choose FreshFixed (Limits 256 256 7 256 256 1)) (repeat 8 12).
Proof.
  apply fixed_segment_count_not_extra_cap.
  - apply Forall_forall. intros x H. apply repeat_spec in H. subst x.
    change (8 <= 8 /\ 8 <= 256). lia.
  - change (96 <= 256). lia.
Qed.

Print Assumptions other_paths_unchanged.
Print Assumptions fixed_transfer_geometry_unchanged.
Print Assumptions fixed_never_admits_more_bytes.
Print Assumptions fixed_segment_count_not_extra_cap.
Print Assumptions canonical_48k_admitted.
