From Stdlib Require Import Bool.

Inductive stage := manifest | payload | replied | refused.

Definition advance (current : stage) (verified current_inode live : bool) : stage :=
  match current with
  | manifest => if verified && current_inode && live then payload else refused
  | payload => if verified && current_inode && live then replied else refused
  | terminal => terminal
  end.

Theorem unverified_manifest_never_posts_payload : forall current_inode live,
  advance manifest false current_inode live = refused.
Proof. reflexivity. Qed.

Theorem withdrawn_read_never_posts_payload : forall verified current_inode,
  advance manifest verified current_inode false = refused.
Proof. intros [] []; reflexivity. Qed.

Theorem reply_requires_verified_payload_for_current_inode : forall verified current_inode live,
  advance payload verified current_inode live = replied ->
  verified = true /\ current_inode = true /\ live = true.
Proof. intros [] [] []; simpl; intuition discriminate. Qed.

Print Assumptions unverified_manifest_never_posts_payload.
Print Assumptions withdrawn_read_never_posts_payload.
Print Assumptions reply_requires_verified_payload_for_current_inode.
