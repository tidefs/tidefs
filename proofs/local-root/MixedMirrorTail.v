(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One serial volume writer records entry to pwrite, its return, and the
   return from fsync on the same monotonic clock used by the file writer.
   No storage event or causal explanation is inferred from these samples. *)
Record sample := Sample { write_start : nat; sync_start : nat; reply : nat }.
Definition after c a b := b - Nat.max c a.
Definition write_tail c s := after c (write_start s) (sync_start s).
Definition sync_tail c s := after c (sync_start s) (reply s).
Definition remaining c (samples : list sample) :=
  length (filter (fun s => c <? reply s) samples).

Theorem one_sample_partitions c s :
  write_start s <= sync_start s -> sync_start s <= reply s ->
  write_tail c s + sync_tail c s = after c (write_start s) (reply s).
Proof. unfold write_tail, sync_tail, after. lia. Qed.

Fixpoint total c samples :=
  match samples with
  | [] => 0
  | s :: rest => write_tail c s + sync_tail c s + total c rest
  end.

(* Samples are ordered and disjoint (one outstanding syscall sequence). *)
Inductive serial : nat -> nat -> list sample -> Prop :=
| serial_end lo hi : lo <= hi -> serial lo hi []
| serial_next lo hi s rest :
    lo <= write_start s -> write_start s <= sync_start s -> sync_start s <= reply s ->
    serial (reply s) hi rest -> serial lo hi (s :: rest).

Lemma serial_bounds lo hi xs : serial lo hi xs -> lo <= hi.
Proof. intro ordered. induction ordered; lia. Qed.

Lemma after_partition c a b d : a <= b -> b <= d ->
  after c a b + after c b d = after c a d.
Proof. unfold after. lia. Qed.

Theorem serial_tail_fits_wall_time lo hi xs :
  serial lo hi xs -> forall c, total c xs <= after c lo hi.
Proof.
  intro ordered. induction ordered; intro c; simpl; [lia|].
  rewrite one_sample_partitions by assumption.
  specialize (IHordered c).
  assert (finish : reply s <= hi) by (eapply serial_bounds; eassumption).
  assert (began : write_start s <= reply s) by lia.
  pose proof (after_partition c (write_start s) (reply s) hi began finish).
  assert (cut : Nat.max c lo <= Nat.max c (write_start s)) by lia.
  unfold after in *. lia.
Qed.

Theorem replies_exactly_on_boundary_are_not_remaining c samples :
  remaining c (Sample 0 0 c :: samples) = remaining c samples.
Proof. unfold remaining. simpl. now rewrite Nat.ltb_irrefl. Qed.

Example crossing_write_and_sync_use_only_time_after_boundary :
  write_tail 3 (Sample 2 4 8) = 1 /\ sync_tail 3 (Sample 2 4 8) = 4 /\
  write_tail 5 (Sample 2 4 8) = 0 /\ sync_tail 5 (Sample 2 4 8) = 3.
Proof. repeat split; reflexivity. Qed.

Print Assumptions one_sample_partitions.
Print Assumptions serial_tail_fits_wall_time.
Print Assumptions replies_exactly_on_boundary_are_not_remaining.
Print Assumptions crossing_write_and_sync_use_only_time_after_boundary.
