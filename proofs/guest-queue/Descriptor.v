(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lists.List Strings.String Lia.
Import ListNotations.
Open Scope nat_scope.

(* One copied direct descriptor, after bounds translation to one fixed region.
   [next] encodes only the NEXT bit; the wire decoder separately rejects other
   flags. Permission, extent, and next are read from the same private copy. *)
Record desc := D { addr : nat; size : nat; writable : bool; next : option nat }.
Fixpoint walk (table : nat -> option desc) (fuel : nat) (seen : list nat) i : option (list (nat*desc)) :=
  match fuel with 0 => None | S n =>
    if existsb (Nat.eqb i) seen then None else
    match table i with None=>None | Some d=> match next d with
    | None=>Some [(i,d)] | Some j => option_map (cons (i,d)) (walk table n (i::seen) j) end end end.
Lemma unseen i seen : existsb (Nat.eqb i) seen = false -> ~In i seen.
Proof. induction seen; simpl; [tauto|]. rewrite orb_false_iff,Nat.eqb_neq; intuition congruence. Qed.
Theorem walk_path table fuel seen i ds : walk table fuel seen i = Some ds ->
  NoDup (map fst ds) /\ (forall k, In k (map fst ds) -> ~In k seen) /\
  (forall k d, In (k,d) ds -> table k = Some d) /\ List.length ds <= fuel.
Proof. revert seen i ds; induction fuel as [|n IH]; intros seen i ds W; simpl in W; [discriminate|].
  destruct (existsb (Nat.eqb i) seen) eqn:E; [discriminate|apply unseen in E].
  destruct (table i) as [d|] eqn:H; [|discriminate]. destruct (next d) as [j|].
  - destruct (walk table n (i::seen) j) as [xs|] eqn:T; inversion W; subst; clear W.
    specialize (IH _ _ _ T) as [nd [fresh [look bound]]]. simpl. split.
    + constructor; [intro B; apply (fresh i B); now left|exact nd].
    + split; [intros k [<-|K]; [exact E|intro J; apply (fresh k K); now right]|].
      split; [intros k v [P|P]; [inversion P; subst; auto|auto]|lia].
  - inversion W; subst; simpl. split; [repeat constructor; simpl; tauto|].
    split; [intros k [<-|[]]; assumption|]. split; [intros k v [P|[]]; inversion P; subst; auto|lia].
Qed.

(* Profile: separate 16-byte header and terminal one-byte status. Direct data
   segments have one direction. Some valid virtio layouts are outside it. *)
Inductive role := Header | InputData | OutputData | Status.
Definition classify (first linked wr : bool) (len : nat) : option role :=
  if first then if linked && negb wr && (len =? 16) then Some Header else None
  else if linked then if len =? 0 then None else Some (if wr then OutputData else InputData)
  else if wr && (len =? 1) then Some Status else None.
Definition linked d := match next d with Some _=>true | None=>false end.
Definition grants first d := classify first (linked d) (writable d) (size d).
Theorem grant_write first d r : grants first d = Some r ->
  (r = OutputData \/ r = Status) -> writable d = true /\ (r = Status -> size d = 1).
Proof. destruct d as [a n w nx]; unfold grants,linked,classify; simpl.
  destruct first,nx,w; simpl; repeat match goal with |- context [Nat.eqb n ?v] => destruct (Nat.eqb n v) eqn:? end;
  try discriminate; intros E H; inversion E; subst; intuition (discriminate || now apply Nat.eqb_eq).
Qed.
Definition write_grant first d := match grants first d with Some OutputData | Some Status => true | _ => false end.
Definition destinations ds := filter (write_grant false) ds.
Theorem destinations_authorized table fuel head h tail d : walk table fuel [] head = Some (h::tail) ->
  In d (destinations (map snd tail)) -> exists index, In (index,d) tail /\ table index = Some d /\ writable d = true.
Proof. intros W I; apply filter_In in I as [I Grant]. apply in_map_iff in I as [[k v] [Eq I]]; simpl in Eq; subst.
  specialize (walk_path _ _ _ _ _ W) as [_ [_ [look _]]]. exists k. split; [exact I|].
  split; [apply look; now right|]. unfold write_grant in Grant. destruct (grants false d) as [r|] eqn:E; try discriminate.
  destruct r; try discriminate.
  - exact (proj1 (grant_write false d OutputData E (or_introl eq_refl))).
  - exact (proj1 (grant_write false d Status E (or_intror eq_refl))).
Qed.

(* A finite rule AST. Its semantics and its emitted Rust match are about the
   exact same ordered rows. [Positive] means no zero-length data descriptors. *)
Inductive width := ExactlyOne | ExactlyHeader | Positive.
Record row := Row { is_first : bool; has_next : bool; device_write : bool; extent : width; as_role : role }.
Definition rules := [Row true true false ExactlyHeader Header;
  Row false true false Positive InputData; Row false true true Positive OutputData; Row false false true ExactlyOne Status].
Definition width_ok w n := match w with ExactlyOne=>n =? 1 | ExactlyHeader=>n =? 16 | Positive=>negb (n =? 0) end.
Fixpoint select (rows:list row) first more wr len := match rows with []=>None | r::rest =>
 if Bool.eqb first (is_first r) && Bool.eqb more (has_next r) && Bool.eqb wr (device_write r) && width_ok (extent r) len
 then Some (as_role r) else select rest first more wr len end.
Theorem rows_exact first more wr n : select rules first more wr n = classify first more wr n.
Proof. destruct first,more,wr; cbn [rules select is_first has_next device_write extent width_ok as_role classify Bool.eqb andb negb];
 repeat match goal with |- context [Nat.eqb n ?v] => destruct (Nat.eqb n v) end; reflexivity. Qed.
Open Scope string_scope.
Definition bit b := if b : bool then "true" else "false".
Definition role_name r := match r with Header=>"Header"|InputData=>"InputData"|OutputData=>"OutputData"|Status=>"Status" end.
Definition check_len w := match w with ExactlyOne=>"len == 1"|ExactlyHeader=>"len == 16"|Positive=>"len > 0" end.
Fixpoint print_rows rows := match rows with []=>"_ => None," | r::xs=>"(" ++ bit (is_first r) ++ ", " ++ bit (has_next r) ++ ", " ++ bit (device_write r) ++ ") if " ++ check_len (extent r) ++ " => Some(Role::" ++ role_name (as_role r) ++ "), " ++ print_rows xs end.
Definition program := "match (first, more, writable) { " ++ print_rows rules ++ " }".

(* The application supplies bytes or a status, never an address. A success
   covers the exact writable data extents; an error writes only the status. *)
Close Scope string_scope.
Definition covers ds d off := In d ds /\ addr d <= off < addr d + size d.
Inductive reply := Bytes (count:nat) | ErrorStatus.
Definition response_plan (data:list desc) status r := match r with
| Bytes n => if n =? fold_right (fun d sum=>size d + sum) 0 data then Some (data ++ [status]) else None
| ErrorStatus=>Some [status] end.
Theorem response_writes_only_grants table fuel head hdr tail data status r planned off :
  walk table fuel [] head = Some (hdr::tail) ->
  Forall (fun d=>In d (destinations (map snd tail))) (status::data) ->
  response_plan data status r = Some planned ->
  (exists d, covers planned d off) ->
  exists k d, In (k,d) tail /\ table k = Some d /\ writable d = true /\ addr d <= off < addr d + size d.
Proof. intros W F P [d [I At]]. assert (mem : In d (status::data)).
  { destruct r; simpl in P.
    - destruct (count =? _) eqn:E; inversion P; subst. apply in_app_iff in I; simpl in *; tauto.
    - inversion P; subst; simpl in *; tauto. }
  rewrite Forall_forall in F. destruct (destinations_authorized _ _ _ _ _ _ W (F d mem)) as [k [InTail [Look Grant]]].
  exists k,d; auto. Qed.

(* Collect the actual output list in chain order. Inputs remain part of the
   validated chain but can never become destinations, even on an error path. *)
Fixpoint collect ds : option (list desc * desc) := match ds with
| []=>None
| d::tail=>match grants false d with
  | Some Status => match tail with []=>Some ([],d) | _=>None end
  | Some InputData => collect tail
  | Some OutputData => match collect tail with Some (out,st)=>Some (d::out,st) | None=>None end
  | _=>None end end.
Lemma collect_grants ds out st : collect ds = Some (out,st) ->
  Forall (fun d=>In d (destinations ds)) (st::out).
Proof. revert out st; induction ds as [|d tail IH]; intros out st C; [discriminate|].
  cbn [collect] in C. destruct (grants false d) as [r|] eqn:G; [|discriminate].
  unfold destinations; cbn [filter]. unfold write_grant at 1; rewrite G.
  destruct r; [discriminate|apply IH; exact C| |].
  - destruct (collect tail) as [[o s]|] eqn:T; inversion C; subst.
    specialize (IH o st eq_refl). inversion IH as [|? ? HS HO]; subst.
    constructor; [now right|]. constructor; [now left|].
    eapply Forall_impl; [|exact HO]. intros x H; now right.
  - destruct tail; inversion C; subst. constructor; [now left|constructor]. Qed.
Theorem walked_response_authorized table fuel head hdr tail out st r planned off :
  walk table fuel [] head = Some (hdr::tail) -> collect (map snd tail) = Some (out,st) ->
  response_plan out st r = Some planned -> (exists d, covers planned d off) ->
  exists k d, In (k,d) tail /\ table k = Some d /\ writable d = true /\ addr d <= off < addr d + size d.
Proof. intros W C. eapply response_writes_only_grants; [exact W|now apply collect_grants]. Qed.
