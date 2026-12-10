From Stdlib Require Import List.
Import ListNotations.

(* A batch reads the exact indexed frame at each position. Stable admitted
   member bytes and the exact normal frame decoder are the I/O contract.
   Reading never changes the receipt reducer; errors are consumed in position
   order rather than returned by whichever worker finishes first. *)
Section Inventory.
Context {Position Frame State Error : Type}.
Variable inspect : Position -> Frame + Error.
Variable accept : State -> Frame -> State + Error.

Fixpoint scan_checked (state : State) (frames : list (Frame + Error))
  : State + Error :=
  match frames with
  | [] => inl state
  | inr error :: _ => inr error
  | inl frame :: more =>
    match accept state frame with
    | inr error => inr error
    | inl next => scan_checked next more
    end
  end.

Fixpoint scan_exact (state : State) (positions : list Position)
  : State + Error :=
  match positions with
  | [] => inl state
  | p :: more =>
    match inspect p with
    | inr error => inr error
    | inl frame =>
      match accept state frame with
      | inr error => inr error
      | inl next => scan_exact next more
      end
    end
  end.

Lemma checked_exact state positions :
  scan_checked state (map inspect positions) = scan_exact state positions.
Proof.
  revert state. induction positions as [|p ps IH]; intro state; simpl; auto.
  destruct (inspect p) as [frame|error]; simpl; auto.
  destruct (accept state frame); auto.
Qed.

Fixpoint scan_batched state (batches : list (list Position)) :=
  match batches with
  | [] => inl state
  | batch :: more =>
    match scan_checked state (map inspect batch) with
    | inr error => inr error
    | inl next => scan_batched next more
    end
  end.

Lemma scan_exact_append state xs ys : scan_exact state (xs ++ ys) =
  match scan_exact state xs with
  | inr error => inr error
  | inl next => scan_exact next ys
  end.
Proof.
  revert state. induction xs as [|x xs IH]; intro state; simpl; auto.
  destruct (inspect x) as [frame|error]; auto.
  destruct (accept state frame); auto.
Qed.

Theorem batches_preserve_exact_inventory_and_first_error state batches :
  scan_batched state batches = scan_exact state (concat batches).
Proof.
  revert state. induction batches as [|b bs IH]; intro state; simpl; auto.
  rewrite checked_exact, scan_exact_append.
  destruct (scan_exact state b); auto.
Qed.
End Inventory.

Print Assumptions batches_preserve_exact_inventory_and_first_error.

(* Given one verified ancestry walk on immutable bytes, projection before
   reversing produces the same chronological candidates as a stable reread.
   No projection reaches the consumer if the ancestry read is refused. *)
Section AncestryProjection.
  Context {Frame Placement Error : Type}.
  Variable project : Frame -> Placement.
  Definition candidates (walk : list Frame + Error) : list Placement + Error :=
    match walk with
    | inl frames => inl (rev (map project frames))
    | inr error => inr error
    end.

  Theorem projected_ancestry_preserves_chronology walk :
    candidates walk =
      match walk with
      | inl frames => inl (map project (rev frames))
      | inr error => inr error
      end.
  Proof. destruct walk; simpl; auto. now rewrite map_rev. Qed.
End AncestryProjection.

Print Assumptions projected_ancestry_preserves_chronology.
