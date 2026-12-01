.PHONY: pdf clean

pdf: derived_signals_reference.pdf

derived_signals_reference.pdf: derived_signals_reference.tex
	@bash ./build_pdf.sh

clean:
	rm -f derived_signals_reference.aux derived_signals_reference.log \
	      derived_signals_reference.out derived_signals_reference.toc \
	      derived_signals_reference.fls derived_signals_reference.fdb_latexmk \
	      derived_signals_reference.synctex.gz derived_signals_reference.pdf
