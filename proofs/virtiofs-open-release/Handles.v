(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith List Bool Lia Strings.String Numbers.DecimalString.
Import ListNotations.
Local Open Scope N_scope.
Definition rows := list (N*N).
Fixpoint find (h:N) (xs:rows) : option N := match xs with []=>None|(k,n)::t=>if h=?k then Some n else find h t end.
Definition remove h (xs:rows) := filter (fun kv=>negb (fst kv =? h)) xs.
Lemma removed h xs : find h (remove h xs)=None.
Proof. induction xs as [|[k n] t IH];cbn;auto;destruct (k=?h) eqn:E;cbn;auto. rewrite N.eqb_sym,E;exact IH. Qed.
Lemma kept k h xs : k<>h -> find k (remove h xs)=find k xs.
Proof. intros H;induction xs as [|[x n] t IH];cbn;auto. destruct(x=?h) eqn:E;cbn. apply N.eqb_eq in E;subst;rewrite (proj2 (N.eqb_neq _ _) H);auto. destruct(k=?x);auto. Qed.
Definition max_id:N := 18446744073709551615.
Definition next limit slots last := if (slots <? limit) && (last <? max_id) then Some (last+1) else None.
Definition open_ limit last (xs:rows) node := match next limit (N.of_nat(List.length xs)) last with
 | Some h=>(h,(h,node)::xs,Some h) | None=>(last,xs,None) end.
Theorem fresh_bounded limit last xs n last' ys h : open_ limit last xs n=(last',ys,Some h) ->
 last<h /\ h<=max_id /\ last'=h /\ N.of_nat(List.length ys)<=limit /\ find h ys=Some n.
Proof. unfold open_,next. destruct ((_ <? _) && (_ <? _)) eqn:E;try discriminate. intros H;inversion H;subst.
 apply andb_true_iff in E as [A B];apply N.ltb_lt in A;apply N.ltb_lt in B;cbn [List.length find];rewrite N.eqb_refl,Nat2N.inj_succ;repeat split;try reflexivity;lia. Qed.
Theorem open_preserves_old limit last xs n last' ys h k : open_ limit last xs n=(last',ys,Some h) -> k<=last -> find k ys=find k xs.
Proof. unfold open_,next. destruct ((_ <? _) && (_ <? _));try discriminate. intros E K;inversion E;subst;cbn [find];destruct(k=?last+1) eqn:C;auto;apply N.eqb_eq in C;lia. Qed.
Definition release h node xs := if match find h xs with Some n=>n=?node|None=>false end then (remove h xs,true) else (xs,false).
Theorem release_once h n xs ys : release h n xs=(ys,true) -> find h xs=Some n /\ release h n ys=(ys,false).
Proof. unfold release. destruct(find h xs) as [v|] eqn:E;try discriminate. destruct(v=?n) eqn:C;try discriminate. intro H;inversion H;subst;apply N.eqb_eq in C;subst;rewrite removed;auto. Qed.
Theorem refused_release_atomic h n xs ys : release h n xs=(ys,false) -> xs=ys.
Proof. unfold release;destruct(find h xs) as [v|];[destruct(v=?n)|];congruence. Qed.
(* Forget changes the reference budget only; release needs the open handle,
   not a residual lookup reference. *)
Definition forget (xs:rows) (refs n:N) := (xs,refs-n).
Theorem release_after_last_forget h n xs refs : release h n (fst (forget xs refs refs))=release h n xs. Proof. reflexivity. Qed.
Inductive guard := WrongOwner | Directory | Mutating | Unsupported | Stale.
Definition rules := [(WrongOwner,13);(Directory,21);(Mutating,30);(Unsupported,95);(Stale,116)].
Definition denied o id flags extra refs g := match g with WrongOwner=>negb o | Directory=>id=?1 | Mutating=>negb(N.land flags 3 =? 0) || N.testbit flags 9 | Unsupported=>negb ((flags=?0)&&(extra=?0)) | Stale=>(id=?0)||(refs=?0) end.
Fixpoint gate o id flags extra refs gs : option N := match gs with []=>None|(g,e)::t=>if denied o id flags extra refs g then Some e else gate o id flags extra refs t end.
Theorem open_admission o id flags extra refs : gate o id flags extra refs rules=None -> o=true /\ id<>1 /\ flags=0 /\ extra=0 /\ id<>0 /\ refs<>0.
Proof. cbn. destruct o;cbn;try discriminate. destruct (id=?1) eqn:I;try discriminate. destruct (negb (_ =? _) || _) eqn:M;try discriminate.
 destruct (negb ((flags=?0)&&(extra=?0))) eqn:U;try discriminate. destruct ((id=?0)||(refs=?0)) eqn:R;try discriminate.
 apply negb_false_iff in U;apply andb_true_iff in U as [F X];apply orb_false_iff in R as [N C];apply N.eqb_eq in F,X;apply N.eqb_neq in I,N,C;tauto. Qed.
Open Scope string_scope.
Definition digits (n:N) := NilZero.string_of_uint (N.to_uint n).
Definition cond g := match g with WrongOwner=>"request_owner != owner"|Directory=>"node == 1"|Mutating=>"flags & 3 != 0 || flags & 512 != 0"|Unsupported=>"flags != 0 || extra != 0"|Stale=>"node == 0 || refs == 0" end.
Fixpoint gates gs := match gs with []=>"{ None }" | (g,e)::t=>"if "++cond g++" { Some("++digits e++") } else "++gates t end.
Set Printing Width 1000.
Redirect "open-gate" Eval vm_compute in gates rules.
Inductive room_test := Capacity | Counter.
Definition room_tests := [Capacity;Counter].
Definition eval_room limit slots last t := match t with Capacity=>N.ltb slots limit|Counter=>N.ltb last max_id end.
Theorem allocation_program limit slots last : (if forallb (eval_room limit slots last) room_tests then Some (last+1)%N else None) = next limit slots last.
Proof. unfold room_tests,next;cbn [forallb eval_room];rewrite andb_true_r;reflexivity. Qed.
Definition room_name t := match t with Capacity=>"slots < limit"|Counter=>"last < u64::MAX" end.
Redirect "open-next" Eval vm_compute in ("if "++String.concat " && " (List.map room_name room_tests)++" { Some(last + 1) } else { None }").
Local Open Scope N_scope.
Definition bounded last xs := forall h n, find h xs=Some n -> h<=last.
Lemma empty_bounded : bounded 0 []. Proof. intros h n;discriminate. Qed.
Lemma opened_fresh limit last xs n last' ys h : bounded last xs -> open_ limit last xs n=(last',ys,Some h) -> find h xs=None /\ bounded last' ys.
Proof. intros B E;pose proof (fresh_bounded _ _ _ _ _ _ _ E) as [L [_ [Eq _]]];subst last'.
 split. destruct(find h xs) as [v|] eqn:C;auto; specialize(B h v C);lia.
 unfold open_,next in E;destruct ((_ <? _) && (_ <? _));try discriminate;inversion E;subst.
 intros k v;cbn [find];destruct(k=?last+1) eqn:C;[apply N.eqb_eq in C;lia|]. intro H;specialize(B k v H);lia. Qed.
Lemma release_preserves_bound last h n xs : bounded last xs -> bounded last (fst(release h n xs)).
Proof. intro B;unfold release;destruct(find h xs) as [v|];cbn;auto;destruct(v=?n);cbn;auto. intros k w E;destruct(N.eq_dec k h);subst;[rewrite removed in E;discriminate|]. rewrite kept in E by assumption;now apply (B k w). Qed.
Inductive response := Opened | HeaderOnly.
Inductive op := Body | Header | Used | ReleaseIndex.
Definition writes r := match r with Opened=>[Body;Header;Used;ReleaseIndex]|HeaderOnly=>[Header;Used;ReleaseIndex] end.
Fixpoint attempts (ok:op->bool) (xs:list op) :=  match xs with []=>[]|x::t=>x::(if ok x:bool then attempts ok t else []) end.
Theorem publishes_handle_after_body ok : In ReleaseIndex (attempts ok (writes Opened)) -> ok Body=true /\ ok Header=true /\ ok Used=true.
Proof. cbn;destruct(ok Body),(ok Header),(ok Used);cbn;intuition discriminate. Qed.
Definition written r:N := match r with Opened=>32|HeaderOnly=>16 end.
Open Scope string_scope.
Definition token a := match a with Body=>"out.body(&body)?;"|Header=>"out.header(written, errno)?;"|Used=>"used.element(written)?;"|ReleaseIndex=>"used.release()?;" end.
Definition emit r := "{ let written = "++digits(written r)++"; "++String.concat " " (List.map token (writes r))++" Ok(()) }".
Redirect "open-positive" Eval vm_compute in emit Opened.
Redirect "release-header" Eval vm_compute in emit HeaderOnly.
(* Equality on option node identities is the implementation's release guard.
   Map lookup and removal are the unverified container boundary. *)
Definition match_node (got:option N) node := match got with Some n=>N.eqb n node|None=>false end.
Theorem release_program h node xs : release h node xs=(if match_node (find h xs) node then (remove h xs,true) else (xs,false)). Proof. reflexivity. Qed.
Theorem release_match_exact got n : match_node got n=true <-> got=Some n.
Proof. destruct got as [x|];cbn;[rewrite N.eqb_eq;intuition congruence|intuition discriminate]. Qed.
