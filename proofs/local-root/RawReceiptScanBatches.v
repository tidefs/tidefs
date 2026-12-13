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

(* Pool first collects all candidates on ONE member, then validates their
   receipt semantics. A later frame error on that member wins over an
   earlier bad receipt. Across members, the first member's failure wins.
   Keep the tentative reduction private until the member finishes. *)
Section MemberInventory.
  Context {Position Frame State Error : Type}.
  Variable inspect : Position -> Frame + Error.
  Variable accept : State -> Frame -> State + Error.

  Fixpoint collect_member (ps : list Position) : list Frame + Error :=
    match ps with
    | [] => inl []
    | p :: more =>
        match inspect p with
        | inr e => inr e
        | inl f => match collect_member more with
                   | inl fs => inl (f :: fs)
                   | inr e => inr e
                   end
        end
    end.

  Definition reduce (pending : State + Error) (f : Frame) : State + Error :=
    match pending with inl s => accept s f | inr e => inr e end.

  Definition collected pending ps : State + Error :=
    match collect_member ps with
    | inl fs => fold_left reduce fs pending
    | inr e => inr e
    end.

  (* Only inspection may terminate the current member early. *)
  Definition defer_error pending f : (State + Error) + Error := inl (reduce pending f).
  Definition finish_member (out : (State + Error) + Error) :=
    match out with inl pending => pending | inr e => inr e end.

  Lemma deferred_member_exact ps pending :
    finish_member (scan_exact inspect defer_error pending ps) = collected pending ps.
  Proof.
    revert pending. induction ps as [|p ps IH]; intro pending; [reflexivity|].
    unfold collected. simpl. destruct (inspect p) as [f|e]; [|reflexivity].
    unfold defer_error at 1. simpl. rewrite IH. unfold collected.
    destruct (collect_member ps); reflexivity.
  Qed.

  Definition stream_member s waves :=
    finish_member (scan_batched inspect defer_error (inl s) waves).

  Theorem waves_match_full_member s waves :
    stream_member s waves = collected (inl s) (concat waves).
  Proof.
    unfold stream_member. rewrite batches_preserve_exact_inventory_and_first_error.
    apply deferred_member_exact.
  Qed.

  Fixpoint ordered_members (check : State -> list (list Position) -> State + Error)
           (s : State) (members : list (list (list Position))) : State + Error :=
    match members with
    | [] => inl s
    | waves :: rest =>
        match check s waves with
        | inl next => ordered_members check next rest
        | inr e => inr e
        end
    end.

  Theorem waves_match_pool_inventory s members :
    ordered_members stream_member s members =
    ordered_members (fun state batches => collected (inl state) (concat batches)) s members.
  Proof.
    revert s. induction members as [|waves more IH]; intro s; [reflexivity|].
    simpl. rewrite waves_match_full_member.
    destruct (collected (inl s) (concat waves)); auto.
  Qed.
End MemberInventory.

Example error_priority_changes_at_member_boundary :
  let fetch := fun good => if (good : bool) then @inl unit nat tt else inr 2 in
  let reject := fun (_ _ : unit) => @inr unit nat 1 in
  let check := stream_member fetch reject in
  ordered_members check tt [[[true]; [false]]] = inr 2 /\
  ordered_members check tt [[[true]]; [[false]]] = inr 1 /\
  scan_exact fetch reject tt [true; false] = inr 1.
Proof. repeat split; reflexivity. Qed.

Print Assumptions waves_match_pool_inventory.
Print Assumptions error_priority_changes_at_member_boundary.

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
