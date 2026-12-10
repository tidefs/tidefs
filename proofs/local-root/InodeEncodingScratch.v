From Stdlib Require Import List.
Import ListNotations.

(* The encoder returns canonical bytes or a refusal. A staging iteration
   clears its reusable buffer before encoding, and the staging consumer
   checks/copies the bytes before the next iteration resets the buffer. *)
Section Scratch.
Context {Inode Byte Verdict Error : Type}.
Variable encode : Inode -> list Byte + Error.
Variable consume : Inode -> list Byte -> Verdict + Error.

Fixpoint fresh (inodes : list Inode) : list Verdict + Error :=
  match inodes with
  | [] => inl []
  | inode :: more =>
    match encode inode with
    | inr error => inr error
    | inl bytes =>
      match consume inode bytes, fresh more with
      | inr error, _ | _, inr error => inr error
      | inl verdict, inl rest => inl (verdict :: rest)
      end
    end
  end.

Definition encode_into (_scratch : list Byte) (inode : Inode) := encode inode.

Fixpoint reusable (scratch : list Byte) (inodes : list Inode) : list Verdict + Error :=
  match inodes with
  | [] => inl []
  | inode :: more =>
    match encode_into scratch inode with
    | inr error => inr error
    | inl bytes =>
      match consume inode bytes, reusable bytes more with
      | inr error, _ | _, inr error => inr error
      | inl verdict, inl rest => inl (verdict :: rest)
      end
    end
  end.

Theorem scratch_preserves_staging_and_first_error inodes scratch :
  reusable scratch inodes = fresh inodes.
Proof.
  revert scratch. induction inodes as [|inode more IH]; intro scratch; simpl; auto.
  unfold encode_into. destruct (encode inode) as [bytes|error]; auto.
  rewrite IH. reflexivity.
Qed.
End Scratch.

Print Assumptions scratch_preserves_staging_and_first_error.
