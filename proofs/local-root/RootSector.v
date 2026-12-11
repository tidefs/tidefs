(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require PairEvidence.
(* A sector consists of a body followed by its checksum. The checksum
   implementation and field parser are inputs. This proof assumes no
   collision resistance: the canonical representation is compared as bytes. *)
Definition body_matches_with {S B R A} (body:S->B) (emit:R->B)
 (eq:B->B->A) (s:S) (r:R) := eq (body s) (emit r).
Section Sector.
Context {Record Body Digest:Type} (emit:Record->Body) (hash:Body->Digest).
Definition sector := (Body*Digest)%type.
Definition checksum_ok (s:sector) := snd s=hash (fst s).
Definition encode r : sector := let b:=emit r in (b,hash b).
Definition body_matches (s:sector) := body_matches_with fst emit (@eq Body) s.
Theorem checked_body_exact s r : checksum_ok s ->
 body_matches s r <-> s=encode r.
Proof. destruct s as [b d];cbv [checksum_ok body_matches body_matches_with encode fst snd].
 intros ->;split;[intros ->;reflexivity|intros [= E _];exact E]. Qed.
Lemma same_record_same_sector p b r : checksum_ok p -> checksum_ok b ->
 body_matches p r -> body_matches b r -> p=b.
Proof. intros P B R S.
 apply (checked_body_exact _ _ P) in R;apply (checked_body_exact _ _ B) in S;congruence. Qed.

(* PairEvidence runs after the two independent decodes. Blank and damaged
   observations do not supply a record or a mirror. *)
Context (eqr:forall r t:Record,{r=t}+{r<>t}) (generation:Record->nat).
Definition observed s slot := forall r, slot=PairEvidence.Present Record r ->
 checksum_ok s /\ body_matches s r.
Theorem mirror_bytes p b a z : observed p a -> observed b z ->
 PairEvidence.choose Record eqr generation a z=PairEvidence.Mirrored -> p=b.
Proof. intros P B M;apply PairEvidence.mirror_exact in M as [r [A Z]].
 destruct (P r A), (B r Z);eauto using same_record_same_sector. Qed.
End Sector.
(* The native adapter cannot reconstruct a full 4 KiB descriptor on its
   stack. Check its bounded fields and all remaining reserved bytes instead.
   Splitting the body leaves canonicality and the checksum test unchanged. *)
Definition compact_body_with {S F A} (fields:S->F) (eq:F->F->A)
 (reserved:S->A) (both:A->A->A) s f := both (eq (fields s) f) (reserved s).
Section Compact.
Context {Record Fields Padding Digest:Type} (fields:Record->Fields) (reserved:Padding).
Variable hash : Fields * Padding -> Digest.
Theorem compact_exact (s:(Fields * Padding) * Digest) (r:Record) :
  checksum_ok hash s ->
  compact_body_with (fun x=>fst (fst x)) (@eq Fields)
    (fun x=>snd (fst x)=reserved) and s (fields r) <->
  s=encode (fun x=>(fields x,reserved)) hash r.
Proof.
  intros H. rewrite <- (checked_body_exact (fun x=>(fields x,reserved)) hash s r H).
  destruct s as [[f p] d];cbv [compact_body_with body_matches body_matches_with fst snd].
  split;[intros [-> ->];reflexivity|intros [= E P];auto].
Qed.
End Compact.

(* The configuration input is determined by the held identity, not the
   sector under inspection. Sharing that computation does not share the
   sector checksum or replace the canonical body comparison. *)
Section Configuration.
Context {Identity Config Record Body Digest : Type}.
Variable topology : Identity -> Config.
Variable fields : Identity -> Config -> Record -> Body.
Variable checksum : Body -> Digest.

Theorem shared_topology_exact held cached sector record :
  cached = topology held -> checksum_ok checksum sector ->
  body_matches (fields held cached) sector record <->
  sector = encode (fields held (topology held)) checksum record.
Proof. intros -> H. now apply checked_body_exact. Qed.
End Configuration.

Local Open Scope string_scope.
Definition code := compact_body_with (fun s=>s++"[..FIELDS]")
 (fun a b=>a++" == "++b) (fun s=>s++"[FIELDS..CHECKSUM].iter().all(|&b| b == 0)")
 (fun a b=>a++" && "++b) "s" "fields".
Redirect "root-body-matches" Eval vm_compute in code.
