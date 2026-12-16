(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* The imported owner owns the counter series. Carrier attach and detach
   may update its count, not the import ID. A new import chooses a fresh
   ID. Freshness of a generated ID is an assumption, not a random proof. *)
Record sample := Sample {
  pool : nat;
  import_id : option nat;
  hits : option nat;
}.

Definition deltas (older newer : sample) : option nat :=
  match import_id older, import_id newer, hits older, hits newer with
  | Some a, Some b, Some x, Some y =>
      if (pool older =? pool newer) && (a =? b) && (x <=? y)
      then Some (y - x) else None
  | _, _, _, _ => None
  end.

Theorem mount_changes_keep_the_series p i x y :
  x <= y -> deltas (Sample p (Some i) (Some x)) (Sample p (Some i) (Some y)) = Some (y - x).
Proof. intros Le. unfold deltas; cbn [import_id pool hits].
  now rewrite !Nat.eqb_refl, (proj2 (Nat.leb_le x y) Le). Qed.

Theorem different_import_does_not_join p old new x y :
  old <> new -> deltas (Sample p (Some old) (Some x)) (Sample p (Some new) (Some y)) = None.
Proof. intros Fresh. unfold deltas; cbn [import_id pool hits].
  now rewrite Nat.eqb_refl, (proj2 (Nat.eqb_neq old new) Fresh). Qed.

Theorem different_pool_does_not_join p q i x y :
  p <> q -> deltas (Sample p (Some i) (Some x)) (Sample q (Some i) (Some y)) = None.
Proof. intros Other. unfold deltas; cbn [import_id pool hits].
  now rewrite (proj2 (Nat.eqb_neq p q) Other). Qed.

Theorem no_identity_or_activity_means_no_delta p i x y :
  deltas (Sample p None (Some x)) (Sample p (Some i) (Some y)) = None /\
  deltas (Sample p (Some i) (Some x)) (Sample p (Some i) None) = None.
Proof. split; reflexivity. Qed.

Print Assumptions mount_changes_keep_the_series.
Print Assumptions different_import_does_not_join.
Print Assumptions different_pool_does_not_join.
Print Assumptions no_identity_or_activity_means_no_delta.
