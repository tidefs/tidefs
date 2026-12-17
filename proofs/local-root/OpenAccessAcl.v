(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.

(* OPEN takes the inode attributes and the access ACL from the same
   projection. Encoding a decoded ACL emits the same ordered entries;
   a payload that does not decode remains unavailable to the permission
   function. The syscall-facing xattr projection is not part of this cut. *)
Section Projection.
Context {Bytes Entry Metadata Caller Decision : Type}.
Variable decode : Bytes -> option (list Entry).
Variable encode : list Entry -> Bytes.
Hypothesis codec_round_trip : forall bytes acl,
  decode bytes = Some acl -> decode (encode acl) = Some acl.
Variable decide : Metadata -> Caller -> option (list Entry) -> Decision.

Definition old_acl (raw : option Bytes) :=
  match raw with
  | Some bytes => decode (match decode bytes with
                          | Some acl => encode acl
                          | None => bytes
                          end)
  | None => None
  end.

Definition projected_acl (raw : option Bytes) :=
  match raw with Some bytes => decode bytes | None => None end.

Theorem direct_decode_preserves_ordered_entries raw :
  old_acl raw = projected_acl raw.
Proof.
  destruct raw as [bytes|]; [|reflexivity].
  unfold old_acl, projected_acl.
  destruct (decode bytes) eqn:decoded; [eapply codec_round_trip; exact decoded|exact decoded].
Qed.

Theorem direct_decode_preserves_permission raw attr caller :
  decide attr caller (old_acl raw) = decide attr caller (projected_acl raw).
Proof. now rewrite direct_decode_preserves_ordered_entries. Qed.
End Projection.

Print Assumptions direct_decode_preserves_ordered_entries.
Print Assumptions direct_decode_preserves_permission.
