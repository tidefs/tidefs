From Stdlib Require Import List.

(* The codec chooses stored bytes and a tag without naming an inode.
   The wire model abstracts integers as fields, not byte encodings. *)
Definition payload := (nat * list nat)%type.
Definition identity := (nat * nat * nat)%type.
Definition frame := (identity * nat * nat * list nat)%type.

Definition bind (id : identity) (p : payload) : frame :=
  let '(codec, stored) := p in (id, codec, length stored, stored).

Theorem binding_preserves_payload id codec stored :
  bind id (codec, stored) = (id, codec, length stored, stored).
Proof. reflexivity. Qed.

Theorem identical_frames_require_identical_binding id other p q :
  bind id p = bind other q -> id = other /\ p = q.
Proof. destruct p, q; cbn; intros H; inversion H; auto. Qed.

Print Assumptions binding_preserves_payload.
Print Assumptions identical_frames_require_identical_binding.
