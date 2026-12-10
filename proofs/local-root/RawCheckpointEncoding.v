(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Import ListNotations.

(* Rows are fixed size; relocation changes addresses but not which births are
   retained. Selection receives the same initial byte length and projected
   geometry in both paths. The encoder's field contents, hashes and I/O are
   outside this model; exact index consistency remains a final-encoding check. *)
Definition encoded_size {A : Type} (rows : list A) := 8 + 65 * length rows.

Theorem relocation_preserves_inventory_length {A B : Type} (move : A -> B) rows :
  encoded_size (map move rows) = encoded_size rows.
Proof. unfold encoded_size. now rewrite map_length. Qed.

Section FinalProjection.
  Context {R G B : Type}.
  Variable choose : nat -> option (G * (R -> R)).
  Variable encode : list R -> B.
  Hypothesis encoded_length : B -> nat.
  Hypothesis fixed_rows : forall rows, encoded_length (encode rows) = encoded_size rows.

  Definition eager rows :=
    let original := encode rows in
    match choose (encoded_length original) with
    | Some (geometry, move) => Some (geometry, encode (map move rows))
    | None => None
    end.

  Definition late rows :=
    match choose (encoded_size rows) with
    | Some (geometry, move) => Some (geometry, encode (map move rows))
    | None => None
    end.

  Theorem same_geometry_and_payload rows : late rows = eager rows.
  Proof. unfold late, eager. now rewrite fixed_rows. Qed.

  Theorem no_placement_no_publication rows :
    choose (encoded_size rows) = None -> late rows = None.
  Proof. unfold late. now intros ->. Qed.
End FinalProjection.
Print Assumptions relocation_preserves_inventory_length.
Print Assumptions same_geometry_and_payload.
Print Assumptions no_placement_no_publication.
