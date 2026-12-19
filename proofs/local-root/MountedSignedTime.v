(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import ZArith Lia.
Open Scope Z_scope.

Definition second := 1000000000.
Definition low := -9223372036854775808.
Definition high := 9223372036854775807.
Definition clamp lo hi n := Z.max lo (Z.min hi n).
Definition compose s ns := clamp low high (s * second + Z.min ns (second - 1)).
Definition split n := (n / second, n mod second).

Theorem representable_times_survive_split_and_compose n :
  low <= n <= high -> compose (fst (split n)) (snd (split n)) = n.
Proof.
  intros [L H].
  assert (0 < second) as P by reflexivity.
  pose proof (Z.mod_pos_bound n second P) as B.
  pose proof (Z.div_mod n second ltac:(pose proof P; lia)) as E.
  assert (n mod second <= second - 1) as R by lia.
  change (Z.max low (Z.min high (n / second * second + Z.min (n mod second) (second - 1))) = n).
  rewrite (Z.min_l _ _ R).
  replace (n / second * second + n mod second) with n by lia.
  rewrite Z.min_r by exact H.
  apply Z.max_r; exact L.
Qed.

Theorem out_of_range_values_saturate s ns :
  let value := s * second + Z.min ns (second - 1) in
  (value < low -> compose s ns = low) /\
  (high < value -> compose s ns = high).
Proof.
  cbv zeta; unfold compose, clamp.
  assert (low < high) as Order by reflexivity.
  split; intros H.
  - rewrite (Z.min_r high _) by lia. apply Z.max_l; lia.
  - rewrite (Z.min_l high _) by lia. apply Z.max_r; lia.
Qed.

Example premature_clamp_changes_the_minimum :
  let '(s, ns) := split low in
  clamp low high (s * second) + ns = low + 145224192.
Proof. reflexivity. Qed.

Definition from_magnitude (before : bool) magnitude :=
  clamp low high (if before then - magnitude else magnitude).

Theorem before_epoch_magnitude_round_trips n :
  low <= n < 0 -> from_magnitude true (Z.abs n) = n.
Proof.
  intros [L N]. unfold from_magnitude, clamp.
  rewrite Z.abs_neq by lia. rewrite Z.opp_involutive.
  assert (0 < high) by reflexivity.
  rewrite Z.min_r by lia. apply Z.max_r; exact L.
Qed.

Print Assumptions representable_times_survive_split_and_compose.
Print Assumptions out_of_range_values_saturate.
Print Assumptions premature_clamp_changes_the_minimum.
Print Assumptions before_epoch_magnitude_round_trips.

(* The retained Pool owner remembers the requested root mount policy.
   Replacing a carrier does not replace that policy, and a read-only
   attachment temporarily projects NoAtime without changing the owner. *)
Inductive atime_policy := StrictAtime | RelativeAtime | NoAtime.

Record mounted_atime := {
  file_atime : atime_policy;
  suppress_dir_atime : bool;
}.

Definition select_atime (saved : option mounted_atime) (read_only : bool)
    : mounted_atime :=
  let requested := match saved with
                   | Some root => root
                   | None => {| file_atime := NoAtime; suppress_dir_atime := false |}
                   end in
  {| file_atime := if read_only then NoAtime else file_atime requested;
     suppress_dir_atime := suppress_dir_atime requested |}.

Theorem writable_remount_preserves_root_atime root :
  select_atime (Some root) false = root.
Proof. now destruct root. Qed.

Theorem read_only_carrier_suppresses_atime saved :
  file_atime (select_atime saved true) = NoAtime.
Proof. reflexivity. Qed.

Theorem named_mount_keeps_noatime read_only :
  file_atime (select_atime None read_only) = NoAtime.
Proof. now destruct read_only. Qed.

Print Assumptions writable_remount_preserves_root_atime.
Print Assumptions read_only_carrier_suppresses_atime.
Print Assumptions named_mount_keeps_noatime.
