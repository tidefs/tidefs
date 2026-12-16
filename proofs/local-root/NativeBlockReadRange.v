(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Import ListNotations.
Section Request.
Context {Byte Extent : Type}.
Variable read_checked : Extent -> option (list Byte).
Variable wanted : Extent -> list Byte.
Hypothesis read_exact : forall e chunk, read_checked e = Some chunk -> chunk = wanted e.

Fixpoint stage (extents : list Extent) : option (list Byte) :=
  match extents with
  | [] => Some []
  | e :: tail =>
      match read_checked e, stage tail with
      | Some chunk, Some rest => Some (chunk ++ rest)
      | _, _ => None
      end
  end.

Definition complete extents before :=
  match stage extents with
  | Some bytes => (true, bytes)
  | None => (false, before)
  end.

Theorem complete_exact extents before bytes :
  complete extents before = (true, bytes) -> bytes = concat (map wanted extents).
Proof.
  unfold complete. revert bytes; induction extents as [|e tail IH]; intros bytes H.
  - simpl in *. now inversion H.
  - simpl in *. destruct (read_checked e) as [chunk|] eqn:E, (stage tail) eqn:S;
      try discriminate. inversion H; subst. rewrite (read_exact e chunk E).
    f_equal. eapply IH. reflexivity.
Qed.

Theorem any_failed_extent_leaves_destination_unchanged e extents before :
  In e extents -> read_checked e = None -> complete extents before = (false, before).
Proof.
  unfold complete. intros Hin Hbad.
  assert (stage extents = None) as ->.
  { induction extents as [|head tail IH]; [contradiction|]. simpl. destruct Hin as [<-|Hin].
    - now rewrite Hbad.
    - rewrite (IH Hin). now destruct (read_checked head). }
  reflexivity.
Qed.
End Request.

(* The cursor's next tile never skips or duplicates bytes; each nonempty
   step increases it.  ext_end is an extent end or the next hole edge. *)
Theorem clipped_step cursor request_end ext_end :
  cursor < request_end -> cursor < ext_end ->
  let stop := Nat.min request_end ext_end in
  cursor < stop /\ stop <= request_end /\ stop <= ext_end /\
  (stop - cursor) + (request_end - stop) = request_end - cursor.
Proof. intros A B. simpl. destruct (Nat.le_ge_cases request_end ext_end); [rewrite Nat.min_l|rewrite Nat.min_r]; lia. Qed.
Print Assumptions complete_exact.
Print Assumptions any_failed_extent_leaves_destination_unchanged.
Print Assumptions clipped_step.
