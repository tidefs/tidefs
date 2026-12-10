From Stdlib Require Import List Bool Arith.
Import ListNotations.

(* One selected object carries a list of complete, canonical inode rows in
   inode order. A singleton and a packed group differ only in their framing.
   The Store seal attests bytes, not the in-memory inode map. *)
Section Objects.
Context {Row : Type}.
Variable id : Row -> nat.
Variable encode : list Row -> list nat.
Variable decode : list nat -> option (list Row).
Hypothesis round_trip : forall rows, decode (encode rows) = Some rows.

Fixpoint read_objects (objects : list (list nat)) : option (list Row) :=
  match objects with
  | [] => Some []
  | obj :: rest =>
    match decode obj, read_objects rest with
    | Some rows, Some more => Some (rows ++ more)
    | _, _ => None
    end
  end.

Theorem same_ordered_rows groups :
  read_objects (map encode groups) = Some (concat groups).
Proof. induction groups as [|group rest IH]; simpl; auto. now rewrite round_trip, IH. Qed.

Theorem exact_bytes_cannot_retain_a_partial_group before after :
  encode before = encode after -> before = after.
Proof.
  intro Encoded.
  assert (Some before = Some after) as Decoded.
  { rewrite <- (round_trip before), <- (round_trip after). now rewrite Encoded. }
  now injection Decoded.
Qed.

Definition select_bytes (wanted : list Row) (prior : list nat) : list nat :=
  if list_eq_dec Nat.eq_dec (encode wanted) prior then prior else encode wanted.

Theorem retain_or_write_has_exact_rows wanted previous :
  decode (select_bytes wanted previous) = Some wanted.
Proof.
  unfold select_bytes.
  destruct (list_eq_dec Nat.eq_dec (encode wanted) previous) as [same|different].
  - rewrite <- same. apply round_trip.
  - apply round_trip.
Qed.

Definition valid_allocation (allocated : list nat) (rows : list Row) : Prop :=
  map id rows = allocated /\ NoDup allocated.

Theorem accepted_groups_have_exactly_the_allocated_rows allocated groups rows :
  read_objects (map encode groups) = Some rows -> valid_allocation allocated rows ->
  map id (concat groups) = allocated /\ NoDup (map id (concat groups)).
Proof.
  intro Loaded. rewrite same_ordered_rows in Loaded. injection Loaded as <-.
  intros [Exact Unique]. now rewrite Exact.
Qed.
End Objects.

(* When provider identity is unchanged, equivalence of the checked
   commitment is the retention witness. As with individual inode objects,
   the digest-to-bytes step is a trusted integrity premise, not a theorem
   about cryptographic collision resistance or physical readback. *)
Print Assumptions same_ordered_rows.
Print Assumptions exact_bytes_cannot_retain_a_partial_group.
Print Assumptions retain_or_write_has_exact_rows.
Print Assumptions accepted_groups_have_exactly_the_allocated_rows.
