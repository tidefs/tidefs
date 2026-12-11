(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* Positions are logical chunk indices, not ordinals in the transport.
   The source map has already passed bounds, order and length validation.
   [verified] reads the exact authenticated row, including its canonical
   target if indirect. The Pool must durably store each local frame before
   selecting this root; ReceiveSelection models that publication boundary. *)
Section Receive.
  Context {Index Ref Bytes Receipt : Type}.
  Variable source : Index -> option Ref.
  Variable verified : Index -> Ref -> option Bytes.
  Variable receipt : Index -> Bytes -> option Receipt.
  Inductive slot := Hole | Owned (body : Bytes) (placement : Receipt).
  Definition install i : option slot :=
    match source i with
    | None => Some Hole
    | Some r => match verified i r with
                | None => None
                | Some b => match receipt i b with
                            | Some p => Some (Owned b p) | None => None end
                end
    end.
  Theorem holes_exact i : install i = Some Hole <-> source i = None.
  Proof. unfold install. destruct (source i) as [r|]; [|easy].
    destruct (verified i r) as [b|]; [destruct (receipt i b)|]; split; discriminate.
  Qed.
  Theorem owned_exact i b p : install i = Some (Owned b p) <->
    exists r, source i = Some r /\ verified i r = Some b /\ receipt i b = Some p.
  Proof.
    unfold install. split.
    - destruct (source i) as [r|] eqn:S; [|discriminate].
      destruct (verified i r) as [v|] eqn:V; [|discriminate].
      destruct (receipt i v) as [q|] eqn:R; [|discriminate].
      intro H; inversion H; subst. exists r; auto.
    - intros [r [S [V R]]]. now rewrite S, V, R.
  Qed.
End Receive.
