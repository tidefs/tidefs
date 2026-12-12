(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool Arith.

(* None is a hole; Some 0 is an authenticated allocation of zero bytes.
   The exclusive live export resolves a staged edit before the committed leaf. *)
Definition effective (base : option nat) (edit : option (option nat)) : option nat :=
  match edit with Some value => value | None => base end.

Definition zero_mapped (block : option nat) : option nat := option_map (fun _ => 0) block.
Definition discard (_ : option nat) : option nat := None.
Definition mapped (block : option nat) := match block with Some _ => true | None => false end.
Definition visible (block : option nat) := match block with Some n => n | None => 0 end.

Theorem zeroout_preserves_live_mapping base edit :
  mapped (zero_mapped (effective base edit)) = mapped (effective base edit).
Proof. unfold zero_mapped; destruct (effective base edit); reflexivity. Qed.

Theorem zeroout_reads_as_zero base edit : visible (zero_mapped (effective base edit)) = 0.
Proof. unfold zero_mapped; destruct (effective base edit); reflexivity. Qed.

Theorem staged_discard_is_not_resurrected base : zero_mapped (effective base (Some None)) = None.
Proof. reflexivity. Qed.

Theorem staged_write_stays_mapped base n : zero_mapped (effective base (Some (Some n))) = Some 0.
Proof. reflexivity. Qed.

Theorem repeated_zeroout_is_idempotent block : zero_mapped (zero_mapped block) = zero_mapped block.
Proof. destruct block; reflexivity. Qed.

Definition Image := nat -> option nat.
Definition edit_range (op : option nat -> option nat) (in_range : nat -> bool) (old : Image) : Image :=
  fun block => if in_range block then op (old block) else old block.

(* reserve succeeded before staging; this model abstracts the existing exact
   selector as a committed transition, not physical-medium behavior. *)
Definition stage (admitted : bool) (old proposed : Image) := if admitted then proposed else old.
Definition recover (selected : bool) (old staged : Image) := if selected then staged else old.

Theorem refused_or_unselected_zeroout_keeps_old admitted selected in_range old block :
  admitted = false \/ selected = false ->
  recover selected old (stage admitted old (edit_range zero_mapped in_range old)) block = old block.
Proof. intros [-> | ->]; [destruct selected|]; reflexivity. Qed.

Theorem selected_zeroout_preserves_mapping_everywhere in_range old block :
  mapped (recover true old (stage true old (edit_range zero_mapped in_range old)) block) =
  mapped (old block).
Proof.
  unfold recover, stage, edit_range. destruct (in_range block); [destruct (old block)|]; reflexivity.
Qed.

Theorem selected_zeroout_leaves_neighbours_exact in_range old block :
  in_range block = false -> recover true old (stage true old (edit_range zero_mapped in_range old)) block = old block.
Proof. unfold recover, stage, edit_range; now intros ->. Qed.

Theorem explicit_discard_unmaps in_range old block :
  in_range block = true -> recover true old (stage true old (edit_range discard in_range old)) block = None.
Proof. unfold recover, stage, edit_range; now intros ->. Qed.

Print Assumptions zeroout_preserves_live_mapping.
Print Assumptions staged_discard_is_not_resurrected.
Print Assumptions refused_or_unselected_zeroout_keeps_old.
Print Assumptions selected_zeroout_preserves_mapping_everywhere.
Print Assumptions selected_zeroout_leaves_neighbours_exact.
Print Assumptions explicit_discard_unmaps.

(* The adapter chooses the same mode for both owners, but a lease failure
   declines before Pool admission. A false NOUNMAP flag permits deallocation. *)
Definition queue_zero (lease_current funded nounmap : bool)
    (in_range : nat -> bool) (old : Image) : Image :=
  stage (lease_current && funded) old
    (edit_range (if nounmap then zero_mapped else discard) in_range old).

Theorem lease_refusal_keeps_mapping_and_bytes funded nounmap in_range old block :
  queue_zero false funded nounmap in_range old block = old block.
Proof. reflexivity. Qed.

Theorem leased_nounmap_matches_local funded in_range old block :
  queue_zero true funded true in_range old block =
  stage funded old (edit_range zero_mapped in_range old) block.
Proof. reflexivity. Qed.

Theorem admitted_linux_zero_modes_differ in_range old block n :
  in_range block = true -> old block = Some n ->
  queue_zero true true true in_range old block = Some 0 /\
  queue_zero true true false in_range old block = None.
Proof.
  intros Hrange Hblock. cbn [queue_zero stage andb].
  unfold edit_range. rewrite Hrange, Hblock. split; reflexivity.
Qed.

Print Assumptions lease_refusal_keeps_mapping_and_bytes.
Print Assumptions leased_nounmap_matches_local.
Print Assumptions admitted_linux_zero_modes_differ.
